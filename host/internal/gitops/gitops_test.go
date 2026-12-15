package gitops

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/host/internal/dispatch/dispatchtest"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

func gitOK(t *testing.T, dir string, args ...string) string {
	t.Helper()
	cmd := exec.Command("git", append([]string{"-C", dir}, args...)...)
	cmd.Env = append(os.Environ(), "GIT_AUTHOR_NAME=t", "GIT_AUTHOR_EMAIL=t@example.invalid", "GIT_COMMITTER_NAME=t", "GIT_COMMITTER_EMAIL=t@example.invalid")
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("git %v: %v\n%s", args, err, out)
	}
	return strings.TrimSpace(string(out))
}

// bareRepo は main と feature の 2 ブランチを持つ bare リポジトリを作る。
func bareRepo(t *testing.T) string {
	t.Helper()
	base := t.TempDir()
	work := filepath.Join(base, "work")
	os.MkdirAll(work, 0o755)
	gitOK(t, work, "init", "-q", "-b", "main")
	os.WriteFile(filepath.Join(work, "README.md"), []byte("hello\n"), 0o644)
	gitOK(t, work, "add", ".")
	gitOK(t, work, "commit", "-q", "-m", "init")
	gitOK(t, work, "branch", "feature")
	bare := filepath.Join(base, "origin.git")
	gitOK(t, base, "clone", "-q", "--bare", work, bare)
	return bare
}

type fixture struct {
	t    *testing.T
	g    *GitOps
	dc   *dispatch.Context
	rec  *dispatchtest.Recorder
	root string
}

func newFixture(t *testing.T) *fixture {
	dc, rec := dispatchtest.Setup(t)
	g := New(dc)
	g.ReposRoot = filepath.Join(t.TempDir(), "repos")
	g.allowLocalURL = true
	t.Cleanup(g.Wait)
	return &fixture{t: t, g: g, dc: dc, rec: rec, root: g.ReposRoot}
}

func (f *fixture) do(typ string, data any) protocol.Envelope {
	f.t.Helper()
	req := dispatchtest.Req(typ, data)
	f.g.Handle(context.Background(), req)
	r, ok := f.rec.Reply(req.ID)
	if !ok {
		f.t.Fatalf("no reply to %s", typ)
	}
	return r
}

func expectErr(t *testing.T, env protocol.Envelope, code protocol.ErrorCode) {
	t.Helper()
	if env.Error == nil || env.Error.Code != code {
		t.Fatalf("expected %s, got %+v data=%s", code, env.Error, env.Data)
	}
}

func expectOK(t *testing.T, env protocol.Envelope) {
	t.Helper()
	if env.Error != nil {
		t.Fatalf("unexpected error %+v", env.Error)
	}
}

// cloneReady は clone して ready になるまで待ち、repoId を返す。
func (f *fixture) cloneReady(url string) string {
	f.t.Helper()
	r := f.do("repo.add", protocol.RepoAdd{URL: url})
	expectOK(f.t, r)
	resp := dispatchtest.Decode[protocol.RepoAddResponse](f.t, r)
	f.g.Wait()
	repo, err := f.dc.Store.GetRepo(context.Background(), resp.RepoID)
	if err != nil || repo.CloneState != protocol.RepoStatusReady {
		f.t.Fatalf("repo = %+v %v; sent = %s", repo, err, dispatchtest.Describe(f.rec.Sent()))
	}
	return resp.RepoID
}

func TestCloneSucceedsWithProgressOrderAndJournal(t *testing.T) {
	f := newFixture(t)
	repoID := f.cloneReady(bareRepo(t))
	var phases []protocol.ClonePhase
	for _, e := range f.rec.OfType("repo.cloneProgress") {
		p := dispatchtest.Decode[protocol.RepoCloneProgress](t, e)
		if p.RepoID != repoID || e.Error != nil {
			t.Fatalf("progress %+v", p)
		}
		if len(phases) == 0 || phases[len(phases)-1] != p.Phase {
			phases = append(phases, p.Phase)
		}
	}
	want := []protocol.ClonePhase{protocol.ClonePhaseConnecting, protocol.ClonePhaseReceiving, protocol.ClonePhaseCheckout, protocol.ClonePhaseDone}
	if !slices.Equal(phases, want) {
		t.Fatalf("phases = %v", phases)
	}
	changed := f.rec.OfType("repo.changed")
	if len(changed) != 2 || changed[0].Seq == nil {
		t.Fatalf("repo.changed = %d", len(changed))
	}
	last := dispatchtest.Decode[protocol.RepoChanged](t, changed[1])
	if last.Repos[0].Status != protocol.RepoStatusReady || last.Repos[0].DefaultBranch != "main" || last.Repos[0].Name != "origin" {
		t.Fatalf("repos = %+v", last.Repos)
	}
	// パスは ULID だけでつくる
	repo, _ := f.dc.Store.GetRepo(context.Background(), repoID)
	if repo.Path != filepath.Join(f.root, repoID, "main") {
		t.Fatalf("path = %s", repo.Path)
	}
	tl := dispatchtest.Decode[protocol.TreeListResponse](t, f.do("tree.list", protocol.TreeList{RepoID: repoID}))
	if len(tl.Worktrees) != 1 || !tl.Worktrees[0].IsMain || tl.Worktrees[0].Branch != "main" || tl.Worktrees[0].SessionID == nil {
		t.Fatalf("tree.list = %+v", tl.Worktrees)
	}
	list := dispatchtest.Decode[protocol.RepoListResponse](t, f.do("repo.list", nil))
	if len(list.Repos) != 1 || list.Repos[0].DefaultBranch != "main" {
		t.Fatalf("repo.list = %+v", list)
	}
}

func TestCloneFailureReportsCloneFailedAndCleansUp(t *testing.T) {
	f := newFixture(t)
	r := f.do("repo.add", protocol.RepoAdd{URL: filepath.Join(t.TempDir(), "missing.git")})
	resp := dispatchtest.Decode[protocol.RepoAddResponse](t, r)
	f.g.Wait()
	progress := f.rec.OfType("repo.cloneProgress")
	last := progress[len(progress)-1]
	if last.Error == nil || last.Error.Code != protocol.ErrorCodeCloneFailed {
		t.Fatalf("last progress %+v", last)
	}
	details := struct {
		Reason string `json:"reason"`
	}{}
	if err := jsonUnmarshal(last.Error.Details, &details); err != nil || details.Reason == "" {
		t.Fatalf("details %s", last.Error.Details)
	}
	repo, _ := f.dc.Store.GetRepo(context.Background(), resp.RepoID)
	if repo.CloneState != protocol.RepoStatusFailed {
		t.Fatalf("state = %s", repo.CloneState)
	}
	if _, err := os.Stat(filepath.Join(f.root, resp.RepoID)); !os.IsNotExist(err) {
		t.Fatal("partial directory should be removed")
	}
	if f.g.isCloning(resp.RepoID) {
		t.Fatal("cloning mark should be cleared")
	}
	// 失敗したリポジトリは削除できる
	expectOK(t, f.do("repo.delete", protocol.RepoDelete{RepoID: resp.RepoID}))
}

func TestRepoAddValidation(t *testing.T) {
	f := newFixture(t)
	for _, u := range []string{"", "file:///tmp/x", "ext::sh -c x", "-oProxy=x", "https://", "a b"} {
		expectErr(t, f.do("repo.add", protocol.RepoAdd{URL: u}), protocol.ErrorCodeInvalidParam)
	}
	f.g.allowLocalURL = false
	expectErr(t, f.do("repo.add", protocol.RepoAdd{URL: bareRepo(t)}), protocol.ErrorCodeInvalidParam)
	expectErr(t, f.do("repo.add", "not an object"), protocol.ErrorCodeInvalidParam)
}

func TestSetHarnessPersists(t *testing.T) {
	f := newFixture(t)
	repoID := f.cloneReady(bareRepo(t))
	expectOK(t, f.do("repo.setHarness", protocol.RepoSetHarness{RepoID: repoID, Harness: protocol.HarnessKindPi}))
	list := dispatchtest.Decode[protocol.RepoListResponse](t, f.do("repo.list", nil))
	if list.Repos[0].Harness != protocol.HarnessKindPi {
		t.Fatal(list.Repos[0].Harness)
	}
	expectOK(t, f.do("repo.setHarness", protocol.RepoSetHarness{RepoID: repoID, Harness: protocol.HarnessKindClaudeCode}))
	list = dispatchtest.Decode[protocol.RepoListResponse](t, f.do("repo.list", nil))
	if list.Repos[0].Harness != protocol.HarnessKindClaudeCode {
		t.Fatal(list.Repos[0].Harness)
	}
	expectOK(t, f.do("repo.setHarness", protocol.RepoSetHarness{RepoID: repoID, Harness: protocol.HarnessKindAntigravity}))
	// ハーネスは Pi・Claude Code・Antigravity だけ。OpenCode は断る
	for _, h := range []protocol.HarnessKind{"opencode"} {
		expectErr(t, f.do("repo.setHarness", protocol.RepoSetHarness{RepoID: repoID, Harness: h}), protocol.ErrorCodeInvalidParam)
	}
	expectErr(t, f.do("repo.setHarness", protocol.RepoSetHarness{RepoID: "01NOPE", Harness: protocol.HarnessKindPi}), protocol.ErrorCodeNotFound)
	expectErr(t, f.do("repo.setHarness", protocol.RepoSetHarness{RepoID: "../x", Harness: protocol.HarnessKindPi}), protocol.ErrorCodeInvalidParam)
	expectErr(t, f.do("repo.setHarness", protocol.RepoSetHarness{RepoID: repoID, Harness: "nope"}), protocol.ErrorCodeInvalidParam)
}

// slowGit は clone のときだけ止まる偽の git（子プロセスも作る）。
func slowGit(t *testing.T) (string, string) {
	t.Helper()
	dir := t.TempDir()
	pidFile := filepath.Join(dir, "child.pid")
	script := "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = clone ] && { sleep 30 & echo $! > " + pidFile + "; wait; exit 1; }; done\nexec git \"$@\"\n"
	p := filepath.Join(dir, "git")
	os.WriteFile(p, []byte(script), 0o755)
	return p, pidFile
}

func TestDeleteRejectedWhileCloning(t *testing.T) {
	f := newFixture(t)
	f.g.GitBin, _ = slowGit(t)
	f.g.CloneTimeout = 500 * time.Millisecond
	resp := dispatchtest.Decode[protocol.RepoAddResponse](t, f.do("repo.add", protocol.RepoAdd{URL: bareRepo(t)}))
	expectErr(t, f.do("repo.delete", protocol.RepoDelete{RepoID: resp.RepoID}), protocol.ErrorCodeInvalidParam)
	f.g.Wait()
}

func TestDeleteRejectsCloningStateInStore(t *testing.T) {
	f := newFixture(t)
	ctx := context.Background()
	f.dc.Store.PutRepo(ctx, store.Repo{ID: "01R", Name: "x", Path: filepath.Join(f.root, "01R", "main"), CloneState: protocol.RepoStatusCloning, DefaultHarness: protocol.HarnessKindPi})
	expectErr(t, f.do("repo.delete", protocol.RepoDelete{RepoID: "01R"}), protocol.ErrorCodeInvalidParam)
}

func TestCloneTimeoutKillsChildAndDescendants(t *testing.T) {
	f := newFixture(t)
	var pidFile string
	f.g.GitBin, pidFile = slowGit(t)
	f.g.CloneTimeout = 300 * time.Millisecond
	start := time.Now()
	resp := dispatchtest.Decode[protocol.RepoAddResponse](t, f.do("repo.add", protocol.RepoAdd{URL: bareRepo(t)}))
	f.g.Wait()
	if time.Since(start) > 5*time.Second {
		t.Fatal("clone did not stop at the timeout")
	}
	progress := f.rec.OfType("repo.cloneProgress")
	last := progress[len(progress)-1]
	if last.Error == nil || !strings.Contains(string(last.Error.Details), "タイムアウト") {
		t.Fatalf("last = %+v", last.Error)
	}
	repo, _ := f.dc.Store.GetRepo(context.Background(), resp.RepoID)
	if repo.CloneState != protocol.RepoStatusFailed {
		t.Fatal(repo.CloneState)
	}
	b, _ := os.ReadFile(pidFile)
	var pid int
	if _, err := fmtSscan(string(b), &pid); err == nil && pid > 0 {
		time.Sleep(100 * time.Millisecond)
		if syscall.Kill(pid, 0) == nil {
			t.Fatalf("descendant %d still alive", pid)
		}
	}
}

func TestTreeCreateDuplicateAndDelete(t *testing.T) {
	f := newFixture(t)
	repoID := f.cloneReady(bareRepo(t))
	r := f.do("tree.create", protocol.TreeCreate{RepoID: repoID, Branch: "work/one"})
	expectOK(t, r)
	wt := dispatchtest.Decode[protocol.WorktreeInfo](t, r)
	if wt.IsMain || wt.SessionID == nil || wt.Branch != "work/one" {
		t.Fatalf("wt = %+v", wt)
	}
	s, _ := f.dc.Store.GetSession(context.Background(), *wt.SessionID)
	if s.WorktreePath != filepath.Join(f.root, repoID, "worktrees", *wt.SessionID) {
		t.Fatalf("path = %s", s.WorktreePath)
	}
	if b := gitOK(t, s.WorktreePath, "rev-parse", "--abbrev-ref", "HEAD"); b != "work/one" {
		t.Fatal(b)
	}
	// 同じブランチは作り直さない
	dup := f.do("tree.create", protocol.TreeCreate{RepoID: repoID, Branch: "work/one"})
	expectErr(t, dup, protocol.ErrorCodeSessionExists)
	if !strings.Contains(string(dup.Error.Details), *wt.SessionID) {
		t.Fatalf("details = %s", dup.Error.Details)
	}
	// origin にあるブランチはそこから作る
	feat := dispatchtest.Decode[protocol.WorktreeInfo](t, f.do("tree.create", protocol.TreeCreate{RepoID: repoID, Branch: "feature"}))
	// 基点ブランチ
	expectOK(t, f.do("tree.create", protocol.TreeCreate{RepoID: repoID, Branch: "from-feature", BaseBranch: "feature"}))
	expectErr(t, f.do("tree.create", protocol.TreeCreate{RepoID: repoID, Branch: "x", BaseBranch: "nope"}), protocol.ErrorCodeInvalidParam)
	for _, b := range []string{"", "-x", "a..b", "a b", "HEAD", "x.lock", ".hidden"} {
		expectErr(t, f.do("tree.create", protocol.TreeCreate{RepoID: repoID, Branch: b}), protocol.ErrorCodeInvalidParam)
	}
	tl := dispatchtest.Decode[protocol.TreeListResponse](t, f.do("tree.list", protocol.TreeList{RepoID: repoID}))
	if len(tl.Worktrees) != 4 || !tl.Worktrees[0].IsMain {
		t.Fatalf("tree.list = %+v", tl.Worktrees)
	}
	// メインは消せない
	expectErr(t, f.do("tree.delete", protocol.TreeDelete{SessionID: *tl.Worktrees[0].SessionID}), protocol.ErrorCodeInvalidParam)
	expectOK(t, f.do("tree.delete", protocol.TreeDelete{SessionID: *feat.SessionID}))
	expectOK(t, f.do("tree.delete", protocol.TreeDelete{SessionID: *wt.SessionID}))
	if _, err := os.Stat(s.WorktreePath); !os.IsNotExist(err) {
		t.Fatal("worktree dir should be gone")
	}
	if _, err := f.dc.Store.GetSession(context.Background(), *wt.SessionID); err != store.ErrNotFound {
		t.Fatal("session should be gone")
	}
	expectErr(t, f.do("tree.delete", protocol.TreeDelete{SessionID: *wt.SessionID}), protocol.ErrorCodeNotFound)
	// 消したブランチ名で作り直せる
	expectOK(t, f.do("tree.create", protocol.TreeCreate{RepoID: repoID, Branch: "work/one"}))
}

func TestTreeListDropsWorktreesRemovedOutsideHost(t *testing.T) {
	f := newFixture(t)
	repoID := f.cloneReady(bareRepo(t))
	gone := dispatchtest.Decode[protocol.WorktreeInfo](t, f.do("tree.create", protocol.TreeCreate{RepoID: repoID, Branch: "gone"}))
	stay := dispatchtest.Decode[protocol.WorktreeInfo](t, f.do("tree.create", protocol.TreeCreate{RepoID: repoID, Branch: "stay"}))
	repo, _ := f.dc.Store.GetRepo(context.Background(), repoID)
	gs, _ := f.dc.Store.GetSession(context.Background(), *gone.SessionID)
	// ホストの外で git worktree remove + ブランチ削除（マージ済みの片付け）
	gitOK(t, repo.Path, "worktree", "remove", "--force", gs.WorktreePath)
	gitOK(t, repo.Path, "branch", "-D", "gone")
	tl := dispatchtest.Decode[protocol.TreeListResponse](t, f.do("tree.list", protocol.TreeList{RepoID: repoID}))
	if len(tl.Worktrees) != 2 || tl.Worktrees[1].Branch != "stay" || *tl.Worktrees[1].SessionID != *stay.SessionID {
		t.Fatalf("tree.list = %+v", tl.Worktrees)
	}
	if _, err := f.dc.Store.GetSession(context.Background(), *gone.SessionID); err != store.ErrNotFound {
		t.Fatal("session of removed worktree should be gone")
	}
}

func TestTreeListDiscoversWorktreesCreatedOutsideHost(t *testing.T) {
	f := newFixture(t)
	repoID := f.cloneReady(bareRepo(t))
	repo, _ := f.dc.Store.GetRepo(context.Background(), repoID)
	extPath := filepath.Join(filepath.Dir(repo.Path), "worktrees", "ai-created")
	gitOK(t, repo.Path, "worktree", "add", "-b", "feat/ai-wt", extPath)

	tl := dispatchtest.Decode[protocol.TreeListResponse](t, f.do("tree.list", protocol.TreeList{RepoID: repoID}))
	if len(tl.Worktrees) != 2 {
		t.Fatalf("tree.list = %+v", tl.Worktrees)
	}
	if !tl.Worktrees[0].IsMain || tl.Worktrees[1].IsMain || tl.Worktrees[1].Branch != "feat/ai-wt" || tl.Worktrees[1].SessionID == nil {
		t.Fatalf("unexpected worktrees: %+v", tl.Worktrees)
	}
	sid := *tl.Worktrees[1].SessionID
	sess, err := f.dc.Store.GetSession(context.Background(), sid)
	if err != nil {
		t.Fatalf("discovered session not in store: %v", err)
	}
	if canonicalPath(sess.WorktreePath) != canonicalPath(extPath) {
		t.Fatalf("worktree path = %q, want %q", sess.WorktreePath, extPath)
	}

	// 2 回目の tree.list でも同じ sessionId を返す（重複登録しない）
	tl2 := dispatchtest.Decode[protocol.TreeListResponse](t, f.do("tree.list", protocol.TreeList{RepoID: repoID}))
	if len(tl2.Worktrees) != 2 || tl2.Worktrees[1].SessionID == nil || *tl2.Worktrees[1].SessionID != sid {
		t.Fatalf("second tree.list = %+v, want session %s", tl2.Worktrees, sid)
	}
}

func TestTreeListSyncsSwitchedBranch(t *testing.T) {
	f := newFixture(t)
	repoID := f.cloneReady(bareRepo(t))
	wt := dispatchtest.Decode[protocol.WorktreeInfo](t, f.do("tree.create", protocol.TreeCreate{RepoID: repoID, Branch: "feat/old"}))
	sess, _ := f.dc.Store.GetSession(context.Background(), *wt.SessionID)
	gitOK(t, sess.WorktreePath, "checkout", "-b", "feat/new")

	tl := dispatchtest.Decode[protocol.TreeListResponse](t, f.do("tree.list", protocol.TreeList{RepoID: repoID}))
	if len(tl.Worktrees) != 2 || tl.Worktrees[1].Branch != "feat/new" || tl.Worktrees[1].SessionID == nil || *tl.Worktrees[1].SessionID != *wt.SessionID {
		t.Fatalf("tree.list after branch switch = %+v", tl.Worktrees)
	}
}

func TestParseWorktreeListPorcelain(t *testing.T) {
	out := strings.Join([]string{
		"worktree /repo/main",
		"HEAD 1111111111111111111111111111111111111111",
		"branch refs/heads/main",
		"",
		"worktree /repo/wt-detached",
		"HEAD abcdef1234567890abcdef1234567890abcdef12",
		"detached",
		"",
		"worktree /repo/wt-gone",
		"HEAD 2222222222222222222222222222222222222222",
		"branch refs/heads/old",
		"prunable gitdir file points to non-existent location",
		"",
	}, "\n")
	wts := parseWorktreeListPorcelain(out)
	if len(wts) != 3 {
		t.Fatalf("len = %d, want 3: %+v", len(wts), wts)
	}
	if wts[0].Branch != "main" || wts[0].Detached || wts[0].Prunable {
		t.Fatalf("wts[0] = %+v", wts[0])
	}
	if !wts[1].Detached || wts[1].Branch != "abcdef1" {
		t.Fatalf("wts[1] = %+v", wts[1])
	}
	if !wts[2].Prunable || wts[2].Branch != "old" {
		t.Fatalf("wts[2] = %+v", wts[2])
	}
}

type abortRecorder struct {
	mu    sync.Mutex
	calls [][]string
}

func (a *abortRecorder) AbortSessionsAndWait(ids []string, _ time.Duration) bool {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.calls = append(a.calls, slices.Sorted(slices.Values(ids)))
	return true
}

func TestDeletesAbortRunsFirst(t *testing.T) {
	f := newFixture(t)
	ab := &abortRecorder{}
	f.dc.AddRunControl(ab)
	repoID := f.cloneReady(bareRepo(t))
	wt := dispatchtest.Decode[protocol.WorktreeInfo](t, f.do("tree.create", protocol.TreeCreate{RepoID: repoID, Branch: "a"}))
	wt2 := dispatchtest.Decode[protocol.WorktreeInfo](t, f.do("tree.create", protocol.TreeCreate{RepoID: repoID, Branch: "b"}))
	expectOK(t, f.do("tree.delete", protocol.TreeDelete{SessionID: *wt.SessionID}))
	if len(ab.calls) != 1 || !slices.Equal(ab.calls[0], []string{*wt.SessionID}) {
		t.Fatalf("calls = %v", ab.calls)
	}
	sessions, _ := f.dc.Store.ListSessions(context.Background(), repoID)
	expectOK(t, f.do("repo.delete", protocol.RepoDelete{RepoID: repoID}))
	if len(ab.calls) != 2 || len(ab.calls[1]) != len(sessions) || !slices.Contains(ab.calls[1], *wt2.SessionID) {
		t.Fatalf("calls = %v", ab.calls)
	}
	if _, err := os.Stat(filepath.Join(f.root, repoID)); !os.IsNotExist(err) {
		t.Fatal("repo container should be gone")
	}
	if _, err := f.dc.Store.GetRepo(context.Background(), repoID); err != store.ErrNotFound {
		t.Fatal("repo should be gone")
	}
	expectErr(t, f.do("repo.delete", protocol.RepoDelete{RepoID: repoID}), protocol.ErrorCodeNotFound)
}

func TestDeletePreservesDBWhenDiskRemovalFails(t *testing.T) {
	if os.Getuid() == 0 {
		t.Skip("root ignores permissions")
	}
	f := newFixture(t)
	repoID := f.cloneReady(bareRepo(t))
	container := filepath.Join(f.root, repoID)
	os.Chmod(container, 0o500)
	defer os.Chmod(container, 0o755)
	expectErr(t, f.do("repo.delete", protocol.RepoDelete{RepoID: repoID}), protocol.ErrorCodeInternal)
	if _, err := f.dc.Store.GetRepo(context.Background(), repoID); err != nil {
		t.Fatal("repo record must stay when disk removal fails")
	}
}

func TestDeleteRefusesPathsOutsideReposRoot(t *testing.T) {
	f := newFixture(t)
	ctx := context.Background()
	outside := t.TempDir()
	victim := filepath.Join(outside, "keep")
	os.MkdirAll(victim, 0o755)
	f.dc.Store.PutRepo(ctx, store.Repo{ID: "01R", Name: "x", Path: victim, CloneState: protocol.RepoStatusReady, DefaultHarness: protocol.HarnessKindPi})
	f.dc.Store.CreateSession(ctx, "01R", "b", "01S", filepath.Join(outside, "wt"), 0)
	os.MkdirAll(filepath.Join(outside, "wt"), 0o755)
	expectErr(t, f.do("repo.delete", protocol.RepoDelete{RepoID: "01R"}), protocol.ErrorCodeInternal)
	expectErr(t, f.do("tree.delete", protocol.TreeDelete{SessionID: "01S"}), protocol.ErrorCodeInternal)
	for _, p := range []string{victim, filepath.Join(outside, "wt")} {
		if _, err := os.Stat(p); err != nil {
			t.Fatalf("%s was removed", p)
		}
	}
}

func TestCheckedDeleteTarget(t *testing.T) {
	root := t.TempDir()
	os.MkdirAll(filepath.Join(root, "R", "worktrees", "S"), 0o755)
	outside := t.TempDir()
	os.Symlink(outside, filepath.Join(root, "R", "link"))
	os.MkdirAll(filepath.Join(root, "Other"), 0o755)
	if got, err := checkedDeleteTarget(root, "R", filepath.Join(root, "R", "worktrees", "S")); err != nil || got == "" {
		t.Fatal(got, err)
	}
	if got, err := checkedDeleteTarget(root, "R", filepath.Join(root, "R", "missing")); err != nil || got != "" {
		t.Fatal(got, err)
	}
	// シンボリックリンクそのものは消してよい（たどらない）が、リンクの先の中は外
	os.MkdirAll(filepath.Join(outside, "inner"), 0o755)
	if _, err := checkedDeleteTarget(root, "R", filepath.Join(root, "R", "link", "inner")); err == nil {
		t.Fatal("path through symlink must be refused")
	}
	if _, err := checkedDeleteTarget(root, "R", filepath.Join(root, "Other")); err == nil {
		t.Fatal("other repo must be refused")
	}
	if _, err := checkedDeleteTarget(root, "..", root); err == nil {
		t.Fatal("bad id must be refused")
	}
	if got, _ := ownedRepoCleanupTarget(root, "R", filepath.Join(root, "R", "main")); got != filepath.Join(root, "R") {
		t.Fatal(got)
	}
}

func TestRecoverInterruptedClones(t *testing.T) {
	f := newFixture(t)
	ctx := context.Background()
	partial := filepath.Join(f.root, "01R", "main")
	os.MkdirAll(partial, 0o755)
	f.dc.Store.PutRepo(ctx, store.Repo{ID: "01R", Name: "x", Path: partial, CloneState: protocol.RepoStatusCloning, DefaultHarness: protocol.HarnessKindPi})
	f.dc.Store.PutRepo(ctx, store.Repo{ID: "01OK", Name: "y", Path: filepath.Join(f.root, "01OK", "main"), CloneState: protocol.RepoStatusReady, DefaultHarness: protocol.HarnessKindPi})
	n, err := f.g.RecoverInterruptedClones(ctx)
	if err != nil || n != 1 {
		t.Fatal(n, err)
	}
	r, _ := f.dc.Store.GetRepo(ctx, "01R")
	if r.CloneState != protocol.RepoStatusFailed {
		t.Fatal(r.CloneState)
	}
	if _, err := os.Stat(filepath.Join(f.root, "01R")); !os.IsNotExist(err) {
		t.Fatal("partial clone should be removed")
	}
}

func TestGitKeepsHostEnvironment(t *testing.T) {
	dir := t.TempDir()
	out := filepath.Join(dir, "env")
	script := "#!/bin/sh\nenv > " + out + "\n"
	p := filepath.Join(dir, "git")
	os.WriteFile(p, []byte(script), 0o755)
	t.Setenv("GIT_SSH_COMMAND", "ssh -i marker")
	t.Setenv("SSH_AUTH_SOCK", "/tmp/marker.sock")
	runGit(context.Background(), p, dir, "status")
	b, _ := os.ReadFile(out)
	for _, want := range []string{"GIT_SSH_COMMAND=ssh -i marker", "SSH_AUTH_SOCK=/tmp/marker.sock"} {
		if !strings.Contains(string(b), want) {
			t.Errorf("missing %s", want)
		}
	}
}

func TestRunGitKillsDescendantHoldingPipes(t *testing.T) {
	dir := t.TempDir()
	p := filepath.Join(dir, "git")
	os.WriteFile(p, []byte("#!/bin/sh\nsleep 30 &\necho done\n"), 0o755)
	start := time.Now()
	r, err := runGit(context.Background(), p, dir)
	if time.Since(start) > 5*time.Second {
		t.Fatal("runGit waited for the descendant")
	}
	_ = r
	_ = err
}

func TestUnknownType(t *testing.T) {
	f := newFixture(t)
	expectErr(t, f.do("repo.nope", nil), protocol.ErrorCodeInvalidParam)
}
