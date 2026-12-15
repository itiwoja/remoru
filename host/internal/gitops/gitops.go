// Package gitops は repo.*・tree.*（リポジトリの登録・clone・削除、ワークツリーの作成・削除）。
//
// 仕様は docs/design/05_api.md「リポジトリ・ワークツリー」・01「リポジトリ登録・削除」「ワークツリー」・
// 04「削除」。git は CLI を子プロセスで動かし、ホストのユーザーの認証をそのまま使う。
// パスにはユーザーの入力（URL・ブランチ名）をつながず、repo_id・session_id（ULID）だけを使う。
package gitops

import (
	"bufio"
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/host/internal/id"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

const (
	// DefaultCloneTimeout は git clone の期限（接続・認証で止まったままにしない）。
	DefaultCloneTimeout = 10 * time.Minute
	// DefaultOpTimeout はワークツリーの操作など、ほかの git の期限。
	DefaultOpTimeout = time.Minute
	// RunAbortWaitTimeout は削除の前に実行の中断を待つ上限。過ぎたら警告して削除を続ける。
	RunAbortWaitTimeout = 10 * time.Second
	// maxStderrPending は clone の stderr で改行を待つあいだ貯める上限。
	maxStderrPending = 64 << 10
)

// GitOps は repo.*・tree.* を処理する。
type GitOps struct {
	dc *dispatch.Context

	// ReposRoot は保存先の既定（config.repos_root が空のとき）。空なら ~/remoru/repos。
	ReposRoot     string
	GitBin        string
	CloneTimeout  time.Duration
	OpTimeout     time.Duration
	allowLocalURL bool

	mu      sync.Mutex
	cloning map[string]bool
	wg      sync.WaitGroup
}

// New は GitOps を作る。
func New(dc *dispatch.Context) *GitOps {
	return &GitOps{
		dc:           dc,
		GitBin:       "git",
		CloneTimeout: DefaultCloneTimeout,
		OpTimeout:    DefaultOpTimeout,
		cloning:      map[string]bool{},
	}
}

// Wait はバックグラウンドの clone が終わるのを待つ（テストと終了処理のため）。
func (g *GitOps) Wait() { g.wg.Wait() }

func (g *GitOps) isCloning(repoID string) bool {
	g.mu.Lock()
	defer g.mu.Unlock()
	return g.cloning[repoID]
}

func (g *GitOps) setCloning(repoID string, on bool) {
	g.mu.Lock()
	defer g.mu.Unlock()
	if on {
		g.cloning[repoID] = true
	} else {
		delete(g.cloning, repoID)
	}
}

// reposRoot は config.repos_root → ReposRoot → ~/remoru/repos の順に保存先を決める。
func (g *GitOps) reposRoot(ctx context.Context) (string, error) {
	cfg, err := g.dc.Store.LoadHostConfig(ctx)
	if err != nil {
		return "", fmt.Errorf("ホスト設定の読み込みに失敗しました: %w", err)
	}
	if cfg.ReposRoot != nil && strings.TrimSpace(*cfg.ReposRoot) != "" {
		return *cfg.ReposRoot, nil
	}
	if g.ReposRoot != "" {
		return g.ReposRoot, nil
	}
	home := os.Getenv("HOME")
	if home == "" {
		return "", errors.New("HOME 環境変数が設定されていません")
	}
	return filepath.Join(home, "remoru", "repos"), nil
}

// Handle は repo.*・tree.* を処理する。
func (g *GitOps) Handle(ctx context.Context, req protocol.Envelope) {
	switch req.Type {
	case "repo.list":
		g.repoList(ctx, req)
	case "repo.add":
		g.repoAdd(ctx, req)
	case "repo.setHarness":
		g.repoSetHarness(ctx, req)
	case "repo.delete":
		g.repoDelete(ctx, req)
	case "tree.list":
		g.treeList(ctx, req)
	case "tree.create":
		g.treeCreate(ctx, req)
	case "tree.delete":
		g.treeDelete(ctx, req)
	default:
		g.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "未対応のメッセージ種別です: "+req.Type, nil)
	}
}

func (g *GitOps) internal(req protocol.Envelope, err error) {
	g.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
}

func (g *GitOps) repoInfos(ctx context.Context) ([]protocol.RepoInfo, error) {
	repos, err := g.dc.Store.ListRepos(ctx)
	if err != nil {
		return nil, err
	}
	out := make([]protocol.RepoInfo, 0, len(repos))
	for _, r := range repos {
		branch := ""
		if r.CloneState == protocol.RepoStatusReady {
			branch = detectDefaultBranch(ctx, g.GitBin, r.Path, g.OpTimeout)
		}
		out = append(out, protocol.RepoInfo{RepoID: r.ID, Name: r.Name, DefaultBranch: branch, Harness: r.DefaultHarness, Status: r.CloneState})
	}
	return out, nil
}

// emitRepoChanged は repo.changed（★）を送る。
func (g *GitOps) emitRepoChanged(ctx context.Context) {
	repos, err := g.repoInfos(ctx)
	if err != nil {
		slog.Error("repo.changed 用のリポジトリ一覧を読めません", "error", err)
		return
	}
	g.dc.JournalEvent(ctx, "repo.changed", protocol.RepoChanged{Repos: repos})
}

func (g *GitOps) repoList(ctx context.Context, req protocol.Envelope) {
	repos, err := g.repoInfos(ctx)
	if err != nil {
		g.internal(req, err)
		return
	}
	g.dc.ReplyOK(req, protocol.RepoListResponse{Repos: repos})
}

func (g *GitOps) repoAdd(ctx context.Context, req protocol.Envelope) {
	var p protocol.RepoAdd
	if !g.dc.Decode(req, &p) {
		return
	}
	url := strings.TrimSpace(p.URL)
	if !validateRepoURL(url, g.allowLocalURL) {
		g.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "リポジトリの URL が不正です", nil)
		return
	}
	name, ok := extractRepoName(url)
	if !ok {
		g.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "URL からリポジトリ名を取得できません", nil)
		return
	}
	root, err := g.reposRoot(ctx)
	if err != nil {
		g.internal(req, err)
		return
	}
	repoID := id.New()
	repoDir := filepath.Join(root, repoID)
	mainPath := filepath.Join(repoDir, "main")
	g.setCloning(repoID, true)
	err = g.dc.Store.PutRepo(ctx, store.Repo{
		ID: repoID, Name: name, RemoteURL: url, Path: mainPath,
		DefaultHarness: protocol.HarnessKindPi, CloneState: protocol.RepoStatusCloning, CreatedAt: time.Now().UnixMilli(),
	})
	if err != nil {
		g.setCloning(repoID, false)
		g.internal(req, err)
		return
	}
	g.dc.ReplyOK(req, protocol.RepoAddResponse{RepoID: repoID, Status: protocol.RepoStatusCloning})
	g.emitRepoChanged(ctx)
	g.wg.Go(func() {
		// clone はリクエストより長く続くので、受け取った ctx の取り消しは引き継がない
		g.runClone(context.WithoutCancel(ctx), repoID, url, repoDir, mainPath)
	})
}

func (g *GitOps) repoSetHarness(ctx context.Context, req protocol.Envelope) {
	var p protocol.RepoSetHarness
	if !g.dc.Decode(req, &p) {
		return
	}
	if !id.Valid(p.RepoID) {
		g.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "repoId が不正です", nil)
		return
	}
	if !validHarness(p.Harness) {
		g.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "ハーネスが不正です", nil)
		return
	}
	if _, err := g.dc.Store.UpdateRepoDefaultHarness(ctx, p.RepoID, p.Harness); errors.Is(err, store.ErrNotFound) {
		g.dc.ReplyError(req, protocol.ErrorCodeNotFound, "リポジトリが見つかりません", nil)
		return
	} else if err != nil {
		g.internal(req, err)
		return
	}
	g.dc.ReplyEmpty(req)
	g.emitRepoChanged(ctx)
}

func validHarness(h protocol.HarnessKind) bool {
	switch h {
	case protocol.HarnessKindPi, protocol.HarnessKindClaudeCode, protocol.HarnessKindAntigravity:
		return true
	}
	return false
}

func (g *GitOps) repoDelete(ctx context.Context, req protocol.Envelope) {
	var p protocol.RepoDelete
	if !g.dc.Decode(req, &p) {
		return
	}
	if !id.Valid(p.RepoID) {
		g.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "repoId が不正です", nil)
		return
	}
	cloningErr := func() {
		g.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "clone 中のリポジトリは削除できません", nil)
	}
	if g.isCloning(p.RepoID) {
		cloningErr()
		return
	}
	repo, err := g.dc.Store.GetRepo(ctx, p.RepoID)
	if errors.Is(err, store.ErrNotFound) {
		g.dc.ReplyError(req, protocol.ErrorCodeNotFound, "リポジトリが見つかりません", nil)
		return
	} else if err != nil {
		g.internal(req, err)
		return
	}
	if repo.CloneState == protocol.RepoStatusCloning || g.isCloning(p.RepoID) {
		cloningErr()
		return
	}
	sessions, err := g.dc.Store.ListSessions(ctx, p.RepoID)
	if err != nil {
		g.internal(req, err)
		return
	}
	root, err := g.reposRoot(ctx)
	if err != nil {
		g.internal(req, err)
		return
	}
	// 消すものはすべて <保存先>/<repo_id> の下に限る。外れたものが 1 つでもあれば何も消さない
	var wtTargets []string
	for _, s := range sessions {
		if s.WorktreePath == repo.Path {
			continue
		}
		t, err := checkedDeleteTarget(root, p.RepoID, s.WorktreePath)
		if err != nil {
			g.internal(req, err)
			return
		}
		if t != "" {
			wtTargets = append(wtTargets, t)
		}
	}
	repoTarget, err := ownedRepoCleanupTarget(root, p.RepoID, repo.Path)
	if err != nil {
		g.internal(req, err)
		return
	}
	// 配下の全セッションの実行（シェル・AI）を止めて、終わってから消す
	ids := make([]string, 0, len(sessions))
	for _, s := range sessions {
		ids = append(ids, s.ID)
	}
	g.dc.AbortRunsAndWait(ids, RunAbortWaitTimeout)
	// 実体を先に消し、消せたときだけ DB から消す
	container := filepath.Join(root, p.RepoID)
	for _, t := range wtTargets {
		if repo.Path == filepath.Join(container, "main") && isUnder(t, container) {
			continue // まとめて消える
		}
		if err := removePath(t); err != nil {
			g.internal(req, fmt.Errorf("ワークツリーディレクトリの削除に失敗しました: %w", err))
			return
		}
	}
	if repoTarget != "" {
		if err := removePath(repoTarget); err != nil {
			g.internal(req, fmt.Errorf("リポジトリディレクトリの削除に失敗しました: %w", err))
			return
		}
	}
	if _, err := g.dc.Store.DeleteRepo(ctx, p.RepoID); err != nil {
		g.internal(req, err)
		return
	}
	for _, sid := range ids {
		if err := g.dc.Attach.RemoveSession(sid); err != nil {
			slog.Warn("スレッドの添付画像を消せません", "session", sid, "error", err)
		}
	}
	g.dc.ReplyEmpty(req)
	g.emitRepoChanged(ctx)
}

func (g *GitOps) treeList(ctx context.Context, req protocol.Envelope) {
	var p protocol.TreeList
	if !g.dc.Decode(req, &p) {
		return
	}
	if !id.Valid(p.RepoID) {
		g.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "repoId が不正です", nil)
		return
	}
	repo, err := g.dc.Store.GetRepo(ctx, p.RepoID)
	if errors.Is(err, store.ErrNotFound) {
		g.dc.ReplyError(req, protocol.ErrorCodeNotFound, "リポジトリが見つかりません", nil)
		return
	} else if err != nil {
		g.internal(req, err)
		return
	}
	sessions, err := g.dc.Store.ListSessions(ctx, p.RepoID)
	if err != nil {
		g.internal(req, err)
		return
	}
	sessions = g.syncWorktrees(ctx, repo, sessions)
	mainReal := canonicalPath(repo.Path)
	var main *protocol.WorktreeInfo
	var linked []protocol.WorktreeInfo
	for _, s := range sessions {
		sid := s.ID
		isMain := s.WorktreePath == repo.Path || (mainReal != "" && canonicalPath(s.WorktreePath) == mainReal)
		info := protocol.WorktreeInfo{Branch: s.Branch, IsMain: isMain, SessionID: &sid}
		if info.IsMain {
			main = &info
		} else {
			linked = append(linked, info)
		}
	}
	slices.SortFunc(linked, func(a, b protocol.WorktreeInfo) int {
		return strings.Compare(a.Branch, b.Branch)
	})
	worktrees := make([]protocol.WorktreeInfo, 0, len(linked)+1)
	if main != nil {
		worktrees = append(worktrees, *main)
	} else if repo.CloneState == protocol.RepoStatusReady {
		if b := detectDefaultBranch(ctx, g.GitBin, repo.Path, g.OpTimeout); b != "" {
			worktrees = append(worktrees, protocol.WorktreeInfo{Branch: b, IsMain: true})
		}
	}
	worktrees = append(worktrees, linked...)
	g.dc.ReplyOK(req, protocol.TreeListResponse{Worktrees: worktrees})
}

// syncWorktrees は `git worktree list --porcelain` とセッションを照合する：
//  1. ホストの外で実体が無くなったワークツリーのセッションを消す
//  2. 既存ワークツリーのブランチが切り替わっていれば追従する
//  3. ホストの外（AI・シェル・端末など）で作られたワークツリーがあればセッションを自動登録する
//
// git が答えられないとき（clone 中・メインが無い・タイムアウト）は何も変えない。
func (g *GitOps) syncWorktrees(ctx context.Context, repo store.Repo, sessions []store.Session) []store.Session {
	if repo.CloneState != protocol.RepoStatusReady {
		return sessions
	}
	wts, ok := listWorktrees(ctx, g.GitBin, repo.Path, g.OpTimeout)
	if !ok {
		return sessions
	}
	livePaths := make(map[string]bool, len(wts))
	liveByPath := make(map[string]gitWorktree, len(wts))
	for _, wt := range wts {
		if wt.Bare || wt.Prunable {
			continue
		}
		if fi, err := os.Stat(wt.RawPath); err != nil || !fi.IsDir() {
			continue
		}
		livePaths[wt.Path] = true
		liveByPath[wt.Path] = wt
	}

	mainReal := canonicalPath(repo.Path)

	// 1. 実体が無くなったワークツリーのセッションを消す
	kept := make([]store.Session, 0, len(sessions))
	for _, s := range sessions {
		isMain := s.WorktreePath == repo.Path || (mainReal != "" && canonicalPath(s.WorktreePath) == mainReal)
		if isMain || !worktreeGone(s.WorktreePath, livePaths) {
			kept = append(kept, s)
			continue
		}
		g.dc.AbortRunsAndWait([]string{s.ID}, RunAbortWaitTimeout)
		if _, err := g.dc.Store.DeleteSession(ctx, s.ID); err != nil {
			slog.Warn("無くなったワークツリーのセッションを消せません", "session", s.ID, "error", err)
			kept = append(kept, s)
			continue
		}
		if err := g.dc.Attach.RemoveSession(s.ID); err != nil {
			slog.Warn("スレッドの添付画像を消せません", "session", s.ID, "error", err)
		}
	}

	// 2. 既存セッションのブランチ名を git の現在ブランチに合わせる
	knownPaths := make(map[string]bool, len(kept))
	knownBranches := make(map[string]bool, len(kept))
	for i := range kept {
		sReal := canonicalPath(kept[i].WorktreePath)
		knownPaths[sReal] = true
		if wt, exists := liveByPath[sReal]; exists && wt.Branch != "" && wt.Branch != kept[i].Branch {
			if updated, err := g.dc.Store.UpdateSessionBranch(ctx, kept[i].ID, wt.Branch); err == nil {
				kept[i] = updated
			} else {
				slog.Warn("ワークツリーのブランチ名を更新できません", "session", kept[i].ID, "branch", wt.Branch, "error", err)
			}
		}
		knownBranches[kept[i].Branch] = true
	}

	// 3. 外で作られたワークツリーをセッションとして登録する
	now := time.Now().UnixMilli()
	for _, wt := range wts {
		if _, alive := liveByPath[wt.Path]; !alive {
			continue
		}
		if knownPaths[wt.Path] || wt.Branch == "" || knownBranches[wt.Branch] {
			continue
		}
		storePath := wt.Path
		if wt.Path == mainReal {
			storePath = repo.Path
		}
		created, err := g.dc.Store.CreateSession(ctx, repo.ID, wt.Branch, id.New(), storePath, now)
		if err != nil {
			var exists *store.WorktreeExistsError
			if errors.As(err, &exists) {
				if existing, gerr := g.dc.Store.GetSessionByBranch(ctx, repo.ID, wt.Branch); gerr == nil {
					if !knownPaths[canonicalPath(existing.WorktreePath)] {
						kept = append(kept, existing)
						knownPaths[canonicalPath(existing.WorktreePath)] = true
						knownBranches[existing.Branch] = true
					}
				}
				continue
			}
			slog.Warn("外で作られたワークツリーを登録できません", "repo", repo.ID, "path", wt.Path, "branch", wt.Branch, "error", err)
			continue
		}
		kept = append(kept, created)
		knownPaths[wt.Path] = true
		knownBranches[created.Branch] = true
	}

	return kept
}

func (g *GitOps) sessionExists(req protocol.Envelope, sessionID string) {
	g.dc.ReplyError(req, protocol.ErrorCodeSessionExists, "同じブランチのワークツリーが既に存在します",
		protocol.SessionExistsDetails{SessionID: sessionID})
}

func (g *GitOps) treeCreate(ctx context.Context, req protocol.Envelope) {
	var p protocol.TreeCreate
	if !g.dc.Decode(req, &p) {
		return
	}
	if !id.Valid(p.RepoID) {
		g.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "repoId が不正です", nil)
		return
	}
	if !validateBranchName(p.Branch) {
		g.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "ブランチ名が不正です", nil)
		return
	}
	base := strings.TrimSpace(p.BaseBranch)
	if base != "" && !validateBranchName(base) {
		g.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "基点ブランチ名が不正です", nil)
		return
	}
	repo, err := g.dc.Store.GetRepo(ctx, p.RepoID)
	if errors.Is(err, store.ErrNotFound) {
		g.dc.ReplyError(req, protocol.ErrorCodeNotFound, "リポジトリが見つかりません", nil)
		return
	} else if err != nil {
		g.internal(req, err)
		return
	}
	if repo.CloneState != protocol.RepoStatusReady {
		g.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "リポジトリの clone が完了していません", nil)
		return
	}
	// 同じブランチのワークツリーがもうあれば作り直さない
	if s, err := g.dc.Store.GetSessionByBranch(ctx, p.RepoID, p.Branch); err == nil {
		g.sessionExists(req, s.ID)
		return
	} else if !errors.Is(err, store.ErrNotFound) {
		g.internal(req, err)
		return
	}
	root, err := g.reposRoot(ctx)
	if err != nil {
		g.internal(req, err)
		return
	}
	sessionID := id.New()
	wtDir := filepath.Join(root, p.RepoID, "worktrees")
	if err := os.MkdirAll(wtDir, 0o755); err != nil {
		g.internal(req, fmt.Errorf("ワークツリー用ディレクトリの作成に失敗しました: %w", err))
		return
	}
	wtPath := filepath.Join(wtDir, sessionID)
	if err := addWorktree(ctx, g.GitBin, repo.Path, wtPath, p.Branch, base, g.OpTimeout); err != nil {
		if rerr := removePath(wtPath); rerr != nil {
			slog.Warn("失敗したワークツリーを片付けられません", "path", wtPath, "error", rerr)
		}
		code := protocol.ErrorCodeInternal
		var we *worktreeError
		if errors.As(err, &we) && we.invalid {
			code = protocol.ErrorCodeInvalidParam
		}
		g.dc.ReplyError(req, code, err.Error(), nil)
		return
	}
	_, err = g.dc.Store.CreateSession(ctx, p.RepoID, p.Branch, sessionID, wtPath, time.Now().UnixMilli())
	if err != nil {
		// 同時のリクエストと競合したら、作った実体を片付けて既にあるセッションを返す
		if cerr := removeWorktree(ctx, g.GitBin, repo.Path, wtPath, g.OpTimeout); cerr != nil {
			slog.Warn("作ったワークツリーを片付けられません", "path", wtPath, "error", cerr)
		}
		var exists *store.WorktreeExistsError
		if errors.As(err, &exists) {
			g.sessionExists(req, exists.ExistingSessionID)
			return
		}
		g.internal(req, err)
		return
	}
	g.dc.ReplyOK(req, protocol.WorktreeInfo{Branch: p.Branch, IsMain: false, SessionID: &sessionID})
}

func (g *GitOps) treeDelete(ctx context.Context, req protocol.Envelope) {
	var p protocol.TreeDelete
	if !g.dc.Decode(req, &p) {
		return
	}
	if !id.Valid(p.SessionID) {
		g.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "sessionId が不正です", nil)
		return
	}
	s, err := g.dc.Store.GetSession(ctx, p.SessionID)
	if errors.Is(err, store.ErrNotFound) {
		g.dc.ReplyError(req, protocol.ErrorCodeNotFound, "セッションが見つかりません", nil)
		return
	} else if err != nil {
		g.internal(req, err)
		return
	}
	repo, err := g.dc.Store.GetRepo(ctx, s.RepoID)
	hasRepo := err == nil
	if err != nil && !errors.Is(err, store.ErrNotFound) {
		g.internal(req, err)
		return
	}
	if hasRepo && repo.Path == s.WorktreePath {
		g.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "メインワークツリーは削除できません", nil)
		return
	}
	root, err := g.reposRoot(ctx)
	if err != nil {
		g.internal(req, err)
		return
	}
	if _, err := checkedDeleteTarget(root, s.RepoID, s.WorktreePath); err != nil {
		g.internal(req, err)
		return
	}
	g.dc.AbortRunsAndWait([]string{s.ID}, RunAbortWaitTimeout)
	if fi, serr := os.Stat(repo.Path); hasRepo && serr == nil && fi.IsDir() {
		err = removeWorktree(ctx, g.GitBin, repo.Path, s.WorktreePath, g.OpTimeout)
	} else if rerr := removePath(s.WorktreePath); rerr != nil {
		err = fmt.Errorf("ワークツリーディレクトリの削除に失敗しました: %w", rerr)
	} else {
		err = nil
	}
	if err != nil {
		g.internal(req, err)
		return
	}
	if _, err := g.dc.Store.DeleteSession(ctx, p.SessionID); err != nil {
		g.internal(req, err)
		return
	}
	if err := g.dc.Attach.RemoveSession(p.SessionID); err != nil {
		slog.Warn("スレッドの添付画像を消せません", "session", p.SessionID, "error", err)
	}
	g.dc.ReplyEmpty(req)
}

// RecoverInterruptedClones は起動時に、前回 cloning のまま止まったリポジトリの途中の実体を消して failed にする。
func (g *GitOps) RecoverInterruptedClones(ctx context.Context) (int, error) {
	repos, err := g.dc.Store.ListRepos(ctx)
	if err != nil {
		return 0, err
	}
	root, rootErr := g.reposRoot(ctx)
	n := 0
	for _, r := range repos {
		if r.CloneState != protocol.RepoStatusCloning {
			continue
		}
		if rootErr == nil {
			if t, err := ownedRepoCleanupTarget(root, r.ID, r.Path); err != nil {
				slog.Warn("中断された clone の実体を消しません", "repo", r.ID, "error", err)
			} else if t != "" {
				if err := removePath(t); err != nil {
					slog.Warn("中断された clone の実体を消せません", "repo", r.ID, "error", err)
				}
			}
		}
		if _, err := g.dc.Store.UpdateRepoCloneState(ctx, r.ID, protocol.RepoStatusFailed); err != nil && !errors.Is(err, store.ErrNotFound) {
			return n, err
		}
		n++
	}
	return n, nil
}

// --- clone ---

type cloneRun struct {
	g        *GitOps
	repoID   string
	phase    protocol.ClonePhase
	received uint64
}

func (c *cloneRun) progress(phase protocol.ClonePhase, msg *string) {
	c.g.dc.SendEvent("repo.cloneProgress", protocol.RepoCloneProgress{RepoID: c.repoID, Phase: phase, ReceivedBytes: c.received, Message: msg})
}

func (c *cloneRun) line(line string) {
	phase, bytes, ok := parseCloneProgressLine(line)
	if !ok {
		return
	}
	if bytes != nil {
		c.received = max(c.received, *bytes)
	}
	if phaseRank(phase) < phaseRank(c.phase) {
		return
	}
	if phase == protocol.ClonePhaseCheckout && phaseRank(c.phase) < phaseRank(protocol.ClonePhaseReceiving) {
		c.phase = protocol.ClonePhaseReceiving
		c.progress(c.phase, nil)
	}
	c.phase = phase
	c.progress(phase, &line)
}

func (g *GitOps) runClone(ctx context.Context, repoID, url, repoDir, mainPath string) {
	c := &cloneRun{g: g, repoID: repoID, phase: protocol.ClonePhaseConnecting}
	c.progress(protocol.ClonePhaseConnecting, nil)
	fail := func(reason string) { g.cloneFailed(ctx, c, repoDir, reason) }
	if err := os.MkdirAll(repoDir, 0o755); err != nil {
		fail("clone 先ディレクトリの作成に失敗しました: " + err.Error())
		return
	}
	cctx, cancel := context.WithTimeout(ctx, g.CloneTimeout)
	defer cancel()
	// ext:: など任意のコマンドを動かすトランスポートは使わせない
	cmd := gitCommand(cctx, g.GitBin, "-c", "protocol.ext.allow=never", "clone", "--progress", "--", url, mainPath)
	stderr, err := cmd.StderrPipe()
	if err != nil {
		fail("git コマンドの起動に失敗しました: " + err.Error())
		return
	}
	if err := cmd.Start(); err != nil {
		fail("git コマンドの起動に失敗しました: " + err.Error())
		return
	}
	var lines []string
	sc := bufio.NewScanner(stderr)
	sc.Buffer(make([]byte, 4096), maxStderrPending)
	sc.Split(splitCRLF)
	for sc.Scan() {
		l := strings.TrimSpace(sc.Text())
		if l == "" {
			continue
		}
		lines = pushLine(lines, l)
		c.line(l)
	}
	if err := sc.Err(); err != nil && !errors.Is(err, os.ErrClosed) {
		lines = pushLine(lines, "stderr 読み取りエラー: "+err.Error())
		io.Copy(io.Discard, stderr)
	}
	werr := cmd.Wait()
	if cctx.Err() != nil && ctx.Err() == nil {
		fail(fmt.Sprintf("git clone がタイムアウトしました（%d ms）", g.CloneTimeout.Milliseconds()))
		return
	}
	if werr != nil {
		var exitErr *exec.ExitError
		if errors.As(werr, &exitErr) {
			ws, _ := exitErr.Sys().(syscall.WaitStatus)
			fail(cloneFailureReason(lines, exitErr.ExitCode(), ws.Signaled()))
		} else {
			fail("git clone の完了待機に失敗しました: " + werr.Error())
		}
		return
	}
	// ローカルの bare リポジトリなどで段階の出力が省かれても connecting → receiving → checkout → done の順にする
	for _, ph := range []protocol.ClonePhase{protocol.ClonePhaseReceiving, protocol.ClonePhaseCheckout} {
		if phaseRank(c.phase) < phaseRank(ph) {
			c.phase = ph
			c.progress(ph, nil)
		}
	}
	branch := detectDefaultBranch(ctx, g.GitBin, mainPath, g.OpTimeout)
	if branch == "" {
		fail("既定ブランチを取得できませんでした")
		return
	}
	// メインワークツリーのセッションと ready をまとめて確定してから done を送る
	if _, _, err := g.dc.Store.CompleteRepoClone(ctx, repoID, branch, id.New(), mainPath, time.Now().UnixMilli()); err != nil {
		slog.Error("clone の完了を保存できません", "repo", repoID, "error", err)
		fail("clone 完了状態の保存に失敗しました: " + err.Error())
		return
	}
	c.progress(protocol.ClonePhaseDone, nil)
	g.setCloning(repoID, false)
	g.emitRepoChanged(ctx)
}

// splitCRLF は \r でも \n でも区切る（git の進捗は \r で上書きする）。
func splitCRLF(data []byte, atEOF bool) (int, []byte, error) {
	if i := bytes.IndexAny(data, "\r\n"); i >= 0 {
		return i + 1, data[:i], nil
	}
	if atEOF && len(data) > 0 {
		return len(data), data, nil
	}
	if len(data) >= maxStderrPending {
		// 改行の来ない出力で太らないよう、ここまでを 1 行として捨て気味に扱う
		return len(data), data, nil
	}
	return 0, nil, nil
}

func (g *GitOps) cloneFailed(ctx context.Context, c *cloneRun, repoDir, reason string) {
	// 途中のディレクトリ（<保存先>/<repo_id>）だけを消し、ほかのリポジトリには触らない
	if err := removePath(repoDir); err != nil {
		slog.Warn("失敗した clone の途中のディレクトリを消せません", "repo", c.repoID, "error", err)
	}
	if _, err := g.dc.Store.UpdateRepoCloneState(ctx, c.repoID, protocol.RepoStatusFailed); err != nil && !errors.Is(err, store.ErrNotFound) {
		slog.Error("clone の失敗を保存できません", "repo", c.repoID, "error", err)
	}
	g.setCloning(c.repoID, false)
	r := reason
	g.dc.SendErrorEvent("repo.cloneProgress",
		protocol.RepoCloneProgress{RepoID: c.repoID, Phase: c.phase, ReceivedBytes: c.received, Message: &r},
		dispatch.ErrBody(protocol.ErrorCodeCloneFailed, "clone に失敗しました", protocol.CloneFailedDetails{Reason: reason}))
	g.emitRepoChanged(ctx)
}

// --- 削除の対象の確認 ---

func isUnder(p, dir string) bool {
	rel, err := filepath.Rel(dir, p)
	return err == nil && rel != ".." && !strings.HasPrefix(rel, "../") && !filepath.IsAbs(rel)
}

// checkedDeleteTarget は target が <root>/<repoID> の下にあるかを、親ディレクトリの実パスで確かめる。
// 無ければ ""、外にあればエラー。
func checkedDeleteTarget(root, repoID, target string) (string, error) {
	outside := func(err error) error {
		msg := "削除対象がリポジトリの保存先の外にあるため削除しません: " + target
		if err != nil {
			msg += ": " + err.Error()
		}
		return errors.New(msg)
	}
	if !id.Valid(repoID) || target == "" {
		return "", outside(nil)
	}
	if _, err := os.Lstat(target); errors.Is(err, os.ErrNotExist) {
		return "", nil
	} else if err != nil {
		return "", outside(err)
	}
	realRoot, err := filepath.EvalSymlinks(root)
	if err != nil {
		return "", outside(err)
	}
	parent, err := filepath.EvalSymlinks(filepath.Dir(target))
	if err != nil {
		return "", outside(err)
	}
	resolved := filepath.Join(parent, filepath.Base(target))
	if isUnder(resolved, filepath.Join(realRoot, repoID)) {
		return target, nil
	}
	return "", outside(nil)
}

// ownedRepoCleanupTarget はリポジトリの実体として消す場所（<root>/<repoID>）を返す。
func ownedRepoCleanupTarget(root, repoID, recordPath string) (string, error) {
	if !id.Valid(repoID) {
		return "", errors.New("repo_id が不正です: " + repoID)
	}
	container := filepath.Join(root, repoID)
	var cand string
	switch {
	case recordPath == filepath.Join(container, "main"):
		cand = container
	case filepath.Base(recordPath) == "main" && filepath.Base(filepath.Dir(recordPath)) == repoID:
		cand = filepath.Dir(recordPath)
	case recordPath != "":
		cand = recordPath
	default:
		return "", nil
	}
	return checkedDeleteTarget(root, repoID, cand)
}
