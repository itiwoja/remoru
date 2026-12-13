// Package filesvc はワークツリーの中のファイルの一覧・読み込み・保存（file.list / file.read / file.save）と、
// 実行の前後の変化をまとめた file.changed。
//
// 仕様は docs/design/05_api.md「ファイル・履歴」・01「ファイル閲覧・編集」。
// ファイルはすべて os.Root（ワークツリーを根にした操作）で開く。`..`・絶対パス・
// ワークツリーの外を指すシンボリックリンクは、途中で差し替えられても外へ抜けられない。
package filesvc

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"io"
	"io/fs"
	"os"
	"path"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"syscall"
	"unicode/utf8"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/host/internal/id"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

// MaxFileSize は読み込み・保存できるテキストファイルの上限（2 MiB）。
const MaxFileSize = 2 << 20

// tmpPrefix は保存の一時ファイルの名前の頭（一覧と変更の検出から除く）。
const tmpPrefix = ".remoru-tmp-"

// Error はファイル操作の失敗。Code が応答のエラーコード。
type Error struct {
	Code    protocol.ErrorCode
	Msg     string
	Details any
}

func (e *Error) Error() string { return e.Msg }

func invalid(msg string) error  { return &Error{Code: protocol.ErrorCodeInvalidParam, Msg: msg} }
func notFound(msg string) error { return &Error{Code: protocol.ErrorCodeNotFound, Msg: msg} }
func internalErr(msg string, err error) error {
	return &Error{Code: protocol.ErrorCodeInternal, Msg: msg + ": " + err.Error()}
}
func conflict(rev, content string) error {
	return &Error{Code: protocol.ErrorCodeFileConflict, Msg: "ファイルが外部で変更されているため保存できません",
		Details: protocol.FileConflictDetails{CurrentRev: rev, CurrentContent: content}}
}

// mapOpenErr は os.Root の失敗を応答のエラーにする。
func mapOpenErr(err error, missing string) error {
	switch {
	case errors.Is(err, fs.ErrNotExist):
		return notFound(missing)
	case errors.Is(err, syscall.ENOTDIR):
		return invalid("パスの途中がディレクトリではありません")
	case errors.Is(err, syscall.ELOOP):
		return invalid("シンボリックリンクをたどれません")
	case strings.Contains(err.Error(), "escapes from parent"):
		return invalid("ワークツリー外のパスは指定できません")
	}
	return internalErr("ファイルを開けませんでした", err)
}

// Rev は内容の SHA-256（16 進 64 文字）。
func Rev(b []byte) string {
	sum := sha256.Sum256(b)
	return hex.EncodeToString(sum[:])
}

// cleanRel は相対パスを `/` 区切りに整える。`..`・絶対パス・NUL は断る。"" はワークツリーの根。
func cleanRel(rel string) (string, error) {
	if strings.ContainsRune(rel, 0) {
		return "", invalid("パスに不正な文字が含まれています")
	}
	if strings.HasPrefix(rel, "/") {
		return "", invalid("ワークツリー外のパスは指定できません")
	}
	var segs []string
	for s := range strings.SplitSeq(rel, "/") {
		switch s {
		case "", ".":
		case "..":
			return "", invalid("ワークツリー外のパスは指定できません")
		default:
			segs = append(segs, s)
		}
	}
	return strings.Join(segs, "/"), nil
}

func openRoot(worktree string) (*os.Root, error) {
	r, err := os.OpenRoot(worktree)
	if errors.Is(err, fs.ErrNotExist) || errors.Is(err, syscall.ENOTDIR) {
		return nil, notFound("ワークツリーのディレクトリが存在しません")
	}
	if err != nil {
		return nil, internalErr("ワークツリーを開けませんでした", err)
	}
	return r, nil
}

// readText は開いたファイルを 2 MiB の上限とバイナリの判定つきで読み、内容と rev を返す。
func readText(f *os.File) (string, string, os.FileMode, error) {
	fi, err := f.Stat()
	if err != nil {
		return "", "", 0, internalErr("ファイルの確認に失敗しました", err)
	}
	if fi.IsDir() {
		return "", "", 0, invalid("ディレクトリは読み込めません")
	}
	if !fi.Mode().IsRegular() {
		return "", "", 0, invalid("通常ファイル以外は読み込めません")
	}
	if fi.Size() > MaxFileSize {
		return "", "", 0, invalid("ファイルサイズが 2MB を超えています")
	}
	b, err := io.ReadAll(io.LimitReader(f, MaxFileSize+1))
	if err != nil {
		return "", "", 0, internalErr("ファイルの読み込みに失敗しました", err)
	}
	if len(b) > MaxFileSize {
		return "", "", 0, invalid("ファイルサイズが 2MB を超えています")
	}
	if bytes.IndexByte(b, 0) >= 0 || !utf8.Valid(b) {
		return "", "", 0, invalid("バイナリファイルは読み込めません")
	}
	return string(b), Rev(b), fi.Mode().Perm(), nil
}

// openExisting は rel をたどって開く（FIFO で止まらないよう O_NONBLOCK）。無ければ nil。
func openExisting(root *os.Root, rel string) (*os.File, error) {
	f, err := root.OpenFile(rel, os.O_RDONLY|syscall.O_NONBLOCK, 0)
	if errors.Is(err, fs.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, mapOpenErr(err, "指定されたファイルが見つかりません")
	}
	return f, nil
}

// Service は file.* を処理する。
type Service struct {
	dc      *dispatch.Context
	watcher *Watcher

	mu    sync.Mutex
	locks map[string]*sync.Mutex
}

// New は Service を作る。watcher は保存した自分の変更を file.changed に出さないために使う。
func New(dc *dispatch.Context, watcher *Watcher) *Service {
	return &Service{dc: dc, watcher: watcher, locks: map[string]*sync.Mutex{}}
}

func (s *Service) sessionLock(id string) *sync.Mutex {
	s.mu.Lock()
	defer s.mu.Unlock()
	l := s.locks[id]
	if l == nil {
		l = &sync.Mutex{}
		s.locks[id] = l
	}
	return l
}

func (s *Service) worktree(ctx context.Context, sessionID string) (string, error) {
	sess, err := s.dc.Store.GetSession(ctx, sessionID)
	if errors.Is(err, store.ErrNotFound) {
		return "", notFound("セッションが見つかりません: " + sessionID)
	}
	if err != nil {
		return "", internalErr("セッションを読めません", err)
	}
	return sess.WorktreePath, nil
}

// Handle は file.* を処理する。
func (s *Service) Handle(ctx context.Context, req protocol.Envelope) {
	var (
		data any
		err  error
	)
	switch req.Type {
	case "file.list":
		var p protocol.FileList
		if !s.dc.Decode(req, &p) {
			return
		}
		data, err = s.List(ctx, p)
	case "file.read":
		var p protocol.FileRead
		if !s.dc.Decode(req, &p) {
			return
		}
		data, err = s.Read(ctx, p)
	case "file.save":
		var p protocol.FileSave
		if !s.dc.Decode(req, &p) {
			return
		}
		err = s.Save(ctx, p)
	default:
		s.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "未対応のメッセージ種別です: "+req.Type, nil)
		return
	}
	var fe *Error
	switch {
	case errors.As(err, &fe):
		s.dc.ReplyError(req, fe.Code, fe.Msg, fe.Details)
	case err != nil:
		s.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
	default:
		s.dc.ReplyOK(req, data)
	}
}

// List はディレクトリ直下の 1 階層を返す（ディレクトリが先、名前順。.git と一時ファイルは除く）。
func (s *Service) List(ctx context.Context, p protocol.FileList) (protocol.FileListResponse, error) {
	wt, err := s.worktree(ctx, p.SessionID)
	if err != nil {
		return protocol.FileListResponse{}, err
	}
	rel, err := cleanRel(p.Path)
	if err != nil {
		return protocol.FileListResponse{}, err
	}
	root, err := openRoot(wt)
	if err != nil {
		return protocol.FileListResponse{}, err
	}
	defer root.Close()
	dirRel := rel
	if dirRel == "" {
		dirRel = "."
	}
	d, err := root.Open(dirRel)
	if err != nil {
		return protocol.FileListResponse{}, mapOpenErr(err, "指定されたディレクトリが見つかりません")
	}
	defer d.Close()
	if fi, err := d.Stat(); err != nil || !fi.IsDir() {
		return protocol.FileListResponse{}, invalid("ディレクトリではありません")
	}
	ents, err := d.ReadDir(-1)
	if err != nil {
		return protocol.FileListResponse{}, internalErr("ディレクトリの読み込みに失敗しました", err)
	}
	out := protocol.FileListResponse{Entries: []protocol.FileEntry{}}
	for _, e := range ents {
		name := e.Name()
		if name == ".git" || strings.HasPrefix(name, tmpPrefix) || !utf8.ValidString(name) {
			continue
		}
		var kind protocol.EntryKind
		switch t := e.Type(); {
		case t.IsDir():
			kind = protocol.EntryKindDir
		case t.IsRegular():
			kind = protocol.EntryKindFile
		case t&fs.ModeSymlink != 0:
			// ワークツリーの中を指すリンクだけ、指す先の種類で出す（外・切れ・循環は出さない）
			fi, err := root.Stat(path.Join(dirRel, name))
			if err != nil {
				continue
			}
			if fi.IsDir() {
				kind = protocol.EntryKindDir
			} else if fi.Mode().IsRegular() {
				kind = protocol.EntryKindFile
			} else {
				continue
			}
		default:
			continue
		}
		out.Entries = append(out.Entries, protocol.FileEntry{Name: name, Kind: kind})
	}
	slices.SortFunc(out.Entries, func(a, b protocol.FileEntry) int {
		if a.Kind != b.Kind {
			if a.Kind == protocol.EntryKindDir {
				return -1
			}
			return 1
		}
		return strings.Compare(a.Name, b.Name)
	})
	return out, nil
}

// Read はテキストファイルを rev とともに返す。
func (s *Service) Read(ctx context.Context, p protocol.FileRead) (protocol.FileReadResponse, error) {
	wt, err := s.worktree(ctx, p.SessionID)
	if err != nil {
		return protocol.FileReadResponse{}, err
	}
	rel, err := cleanRel(p.Path)
	if err != nil {
		return protocol.FileReadResponse{}, err
	}
	if rel == "" {
		return protocol.FileReadResponse{}, invalid("ファイルパスを指定してください")
	}
	root, err := openRoot(wt)
	if err != nil {
		return protocol.FileReadResponse{}, err
	}
	defer root.Close()
	f, err := openExisting(root, rel)
	if err != nil {
		return protocol.FileReadResponse{}, err
	}
	if f == nil {
		return protocol.FileReadResponse{}, notFound("指定されたファイルが見つかりません")
	}
	defer f.Close()
	content, rev, _, err := readText(f)
	if err != nil {
		return protocol.FileReadResponse{}, err
	}
	return protocol.FileReadResponse{Path: rel, Rev: rev, Content: content}, nil
}

// Save は baseRev を照合して保存する。合わなければ FILE_CONFLICT（今の内容つき）。
//   - 新規（baseRev 空）は一時ファイルからのハードリンクで置き、外で同時に作られたら衝突にする
//   - 既存は一時ファイルに書いてから、置き換える直前に baseRev をもう一度確かめて rename する
func (s *Service) Save(ctx context.Context, p protocol.FileSave) error {
	if len(p.Content) > MaxFileSize {
		return invalid("ファイルサイズが 2MB を超えています")
	}
	if strings.IndexByte(p.Content, 0) >= 0 {
		return invalid("バイナリデータは保存できません")
	}
	wt, err := s.worktree(ctx, p.SessionID)
	if err != nil {
		return err
	}
	rel, err := cleanRel(p.Path)
	if err != nil {
		return err
	}
	if rel == "" {
		return invalid("ファイルパスを指定してください")
	}
	l := s.sessionLock(p.SessionID)
	l.Lock()
	defer l.Unlock()
	root, err := openRoot(wt)
	if err != nil {
		return err
	}
	defer root.Close()
	// 末尾がワークツリーの中を指すリンクなら、指す先のファイルを書き換える
	target, err := resolveLeaf(root, wt, rel)
	if err != nil {
		return err
	}
	return s.save(root, p.SessionID, rel, target, p.BaseRev, p.Content, saveHooks{})
}

// saveHooks はテストで保存の途中に割り込むためのもの。
type saveHooks struct {
	beforeCommit func()
}

func (s *Service) save(root *os.Root, sessionID, rel, target, baseRev, content string, hooks saveHooks) error {
	mode := os.FileMode(0o600)
	existing := false
	f, err := openExisting(root, target)
	if err != nil {
		return err
	}
	if f != nil {
		fi, serr := f.Stat()
		if serr == nil && fi.IsDir() {
			f.Close()
			return invalid("ディレクトリへは保存できません")
		}
		cur, rev, m, err := readText(f)
		f.Close()
		if err != nil {
			var fe *Error
			if errors.As(err, &fe) && fe.Msg == "通常ファイル以外は読み込めません" {
				return invalid("通常ファイル以外へは保存できません")
			}
			return err
		}
		if rev != baseRev {
			return conflict(rev, cur)
		}
		mode, existing = m, true
	} else if baseRev != "" {
		return notFound("保存先のファイルが見つかりません")
	}

	tmp := path.Join(path.Dir(target), tmpPrefix+id.New())
	tf, err := root.OpenFile(tmp, os.O_WRONLY|os.O_CREATE|os.O_EXCL|syscall.O_NOFOLLOW, 0o600)
	if errors.Is(err, fs.ErrNotExist) {
		return notFound("保存先のディレクトリが見つかりません")
	}
	if err != nil {
		return mapOpenErr(err, "保存先のディレクトリが見つかりません")
	}
	committed := false
	defer func() {
		if !committed {
			root.Remove(tmp)
		}
	}()
	// 本文を書く前に、最終の権限（元のファイルの権限 / 新規は 0600）にしておく
	if err := tf.Chmod(mode); err != nil {
		tf.Close()
		return internalErr("一時ファイルの権限設定に失敗しました", err)
	}
	_, werr := tf.WriteString(content)
	cerr := tf.Close()
	if err := errors.Join(werr, cerr); err != nil {
		return internalErr("ファイルの書き込みに失敗しました", err)
	}
	if hooks.beforeCommit != nil {
		hooks.beforeCommit()
	}
	newRev := Rev([]byte(content))
	if !existing {
		s.watcher.recordSelfSave(sessionID, rel, newRev)
		if err := root.Link(tmp, target); err != nil {
			s.watcher.clearSelfSave(sessionID, rel, newRev)
			if errors.Is(err, fs.ErrExist) {
				return conflictFromExisting(root, target)
			}
			return internalErr("ファイルの保存に失敗しました", err)
		}
		return nil // tmp は defer で消える
	}
	// 置き換える直前にもう一度確かめて、外の更新との競合の窓を小さくする
	f, err = openExisting(root, target)
	if err != nil {
		return err
	}
	if f == nil {
		return notFound("保存先のファイルが見つかりません")
	}
	cur, rev, _, err := readText(f)
	f.Close()
	if err != nil {
		return err
	}
	if rev != baseRev {
		return conflict(rev, cur)
	}
	s.watcher.recordSelfSave(sessionID, rel, newRev)
	if err := root.Rename(tmp, target); err != nil {
		s.watcher.clearSelfSave(sessionID, rel, newRev)
		return internalErr("ファイルの保存に失敗しました", err)
	}
	committed = true
	return nil
}

func conflictFromExisting(root *os.Root, rel string) error {
	f, err := openExisting(root, rel)
	if err != nil {
		return err
	}
	if f == nil {
		return conflict("", "")
	}
	defer f.Close()
	cur, rev, _, err := readText(f)
	if err != nil {
		return err
	}
	return conflict(rev, cur)
}

// resolveLeaf は末尾がシンボリックリンクなら、ワークツリーの中の指す先の相対パスを返す。
// 外を指す・切れている・ディレクトリを指すリンクは断る。リンクでなければ rel のまま。
func resolveLeaf(root *os.Root, wt, rel string) (string, error) {
	fi, err := root.Lstat(rel)
	if errors.Is(err, fs.ErrNotExist) {
		return rel, nil
	}
	if err != nil {
		return "", mapOpenErr(err, "保存先のディレクトリが見つかりません")
	}
	if fi.Mode()&fs.ModeSymlink == 0 {
		return rel, nil
	}
	sfi, err := root.Stat(rel)
	if err != nil {
		return "", invalid("ワークツリー外を指すシンボリックリンクには保存できません")
	}
	if sfi.IsDir() {
		return "", invalid("ディレクトリはファイルとして操作できません")
	}
	realRoot, err := filepath.EvalSymlinks(wt)
	if err != nil {
		return "", internalErr("ワークツリーを開けませんでした", err)
	}
	real, err := filepath.EvalSymlinks(filepath.Join(wt, filepath.FromSlash(rel)))
	if err != nil {
		return "", invalid("シンボリックリンクをたどれません")
	}
	r, err := filepath.Rel(realRoot, real)
	if err != nil || r == ".." || strings.HasPrefix(r, ".."+string(filepath.Separator)) {
		return "", invalid("ワークツリー外を指すシンボリックリンクには保存できません")
	}
	return filepath.ToSlash(r), nil
}
