package filesvc

import (
	"context"
	"io"
	"io/fs"
	"log/slog"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"syscall"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/internal/protocol"
)

const (
	// maxScanEntries は 1 回の走査で見る上限（暴走しないため）。
	maxScanEntries = 200_000
	// maxHashBytes より大きいファイルは rev を計算しない（変化の通知から外す）。
	maxHashBytes = 64 << 20
)

// fileStat は変化を見分けるためのファイルの印。
type fileStat struct {
	size  int64
	mtime int64
	ino   uint64
	mode  fs.FileMode
}

// snapshot はワークツリーの中の通常ファイル（.git と一時ファイルを除く）。キーは `/` 区切りの相対パス。
type snapshot map[string]fileStat

// scan はワークツリーを走査する。シンボリックリンクはたどらない。
func scan(root string) snapshot {
	snap := snapshot{}
	n := 0
	filepath.WalkDir(root, func(p string, d fs.DirEntry, err error) error {
		if err != nil {
			if p == root {
				return err
			}
			return nil
		}
		n++
		if n > maxScanEntries {
			return filepath.SkipAll
		}
		name := d.Name()
		if d.IsDir() {
			if name == ".git" && p != root {
				return filepath.SkipDir
			}
			return nil
		}
		if !d.Type().IsRegular() || strings.HasPrefix(name, tmpPrefix) {
			return nil
		}
		fi, err := d.Info()
		if err != nil {
			return nil
		}
		rel, err := filepath.Rel(root, p)
		if err != nil {
			return nil
		}
		st := fileStat{size: fi.Size(), mtime: fi.ModTime().UnixNano(), mode: fi.Mode()}
		if sys, ok := fi.Sys().(*syscall.Stat_t); ok {
			st.ino = sys.Ino
		}
		snap[filepath.ToSlash(rel)] = st
		return nil
	})
	return snap
}

// sessionWatch はセッション 1 つの、重なった実行で共有する基準。
type sessionWatch struct {
	root      string // 実パス
	active    int
	baseline  snapshot
	selfSaves map[string]string
}

// Watcher は実行の前後でワークツリーを走査して比べ、変わったファイルを file.changed（★）で 1 回送る。
// 同じセッションで実行が重なったら基準を共有し、実行が終わるたびに基準を今の状態に進める。
// dispatch.FileWatcher を満たす。
type Watcher struct {
	mu       sync.Mutex
	sessions map[string]*sessionWatch
}

// NewWatcher は Watcher を作る。
func NewWatcher() *Watcher { return &Watcher{sessions: map[string]*sessionWatch{}} }

// BeginRun は実行の前に基準を取る（同じセッションで動いていれば共有する）。取れなければ nil。
func (w *Watcher) BeginRun(sessionID, worktreePath string) dispatch.Run {
	real, err := filepath.EvalSymlinks(worktreePath)
	if err != nil {
		slog.Warn("ワークツリーを開けないためファイルの変化を集めません", "session", sessionID, "error", err)
		return nil
	}
	w.mu.Lock()
	if sw := w.sessions[sessionID]; sw != nil && sw.root == real && sw.active > 0 {
		sw.active++
		w.mu.Unlock()
		return &run{w: w, sessionID: sessionID, sw: sw}
	}
	w.mu.Unlock()
	snap := scan(real) // 走査は鍵の外で行う
	w.mu.Lock()
	defer w.mu.Unlock()
	if sw := w.sessions[sessionID]; sw != nil && sw.root == real && sw.active > 0 {
		// 走査のあいだに別の実行が始めていたらそちらを使う
		sw.active++
		return &run{w: w, sessionID: sessionID, sw: sw}
	}
	sw := &sessionWatch{root: real, active: 1, baseline: snap, selfSaves: map[string]string{}}
	w.sessions[sessionID] = sw
	return &run{w: w, sessionID: sessionID, sw: sw}
}

func (w *Watcher) recordSelfSave(sessionID, rel, rev string) {
	if w == nil {
		return
	}
	w.mu.Lock()
	defer w.mu.Unlock()
	if sw := w.sessions[sessionID]; sw != nil {
		sw.selfSaves[rel] = rev
	}
}

func (w *Watcher) clearSelfSave(sessionID, rel, rev string) {
	if w == nil {
		return
	}
	w.mu.Lock()
	defer w.mu.Unlock()
	if sw := w.sessions[sessionID]; sw != nil && sw.selfSaves[rel] == rev {
		delete(sw.selfSaves, rel)
	}
}

type run struct {
	w         *Watcher
	sessionID string
	sw        *sessionWatch
	once      sync.Once
}

// Finish は基準と今の状態を比べて file.changed を送る。out が nil なら送らずに片付けだけする。
func (r *run) Finish(ctx context.Context, out dispatch.Out) {
	r.once.Do(func() { r.finish(ctx, out) })
}

func (r *run) finish(ctx context.Context, out dispatch.Out) {
	now := scan(r.sw.root)
	w := r.w
	w.mu.Lock()
	base := r.sw.baseline
	selfSaves := r.sw.selfSaves
	r.sw.baseline = now
	r.sw.selfSaves = map[string]string{}
	r.sw.active--
	if r.sw.active == 0 && w.sessions[r.sessionID] == r.sw {
		delete(w.sessions, r.sessionID)
	}
	w.mu.Unlock()
	if out == nil {
		return
	}
	changes := diff(r.sw.root, base, now, selfSaves)
	if len(changes) == 0 {
		return
	}
	if _, err := out.JournalEvent(ctx, "file.changed", protocol.FileChanged{SessionID: r.sessionID, Changes: changes}); err != nil {
		slog.Warn("file.changed をジャーナルに残せません", "session", r.sessionID, "error", err)
	}
}

// diff は消えたファイル（rev は空）と、増えた・変わったファイル（今の rev）を返す。
// file.save で自分が書いたもの（rev が一致）は除く。
func diff(root string, base, now snapshot, selfSaves map[string]string) []protocol.FileChange {
	var changes []protocol.FileChange
	for p := range base {
		if _, ok := now[p]; !ok {
			changes = append(changes, protocol.FileChange{Path: p, Rev: ""})
		}
	}
	rootFS, err := os.OpenRoot(root)
	if err != nil {
		return nil
	}
	defer rootFS.Close()
	for p, st := range now {
		if old, ok := base[p]; ok && old == st {
			continue
		}
		if st.size > maxHashBytes {
			continue
		}
		rev, ok := hashFile(rootFS, p)
		if !ok {
			continue
		}
		if selfSaves[p] == rev {
			continue
		}
		changes = append(changes, protocol.FileChange{Path: p, Rev: rev})
	}
	slices.SortFunc(changes, func(a, b protocol.FileChange) int { return strings.Compare(a.Path, b.Path) })
	return changes
}

func hashFile(root *os.Root, rel string) (string, bool) {
	f, err := root.OpenFile(rel, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return "", false
	}
	defer f.Close()
	b, err := io.ReadAll(io.LimitReader(f, maxHashBytes+1))
	if err != nil || len(b) > maxHashBytes {
		return "", false
	}
	return Rev(b), true
}
