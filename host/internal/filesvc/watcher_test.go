package filesvc

import (
	"context"
	"os"
	"path/filepath"
	"testing"

	"github.com/itiwoja/remoru/host/internal/dispatch/dispatchtest"
	"github.com/itiwoja/remoru/internal/protocol"
)

func changesOf(t *testing.T, f *fixture) [][]protocol.FileChange {
	var out [][]protocol.FileChange
	for _, e := range f.rec.OfType("file.changed") {
		if e.Seq == nil {
			t.Fatal("file.changed must be journaled")
		}
		c := dispatchtest.Decode[protocol.FileChanged](t, e)
		if c.SessionID != sid {
			t.Fatal(c.SessionID)
		}
		out = append(out, c.Changes)
	}
	return out
}

func TestWatcherBatchesChangesIntoOneEvent(t *testing.T) {
	f := newFixture(t)
	f.write("keep.txt", "k", 0o644)
	f.write("edit.txt", "v1", 0o644)
	f.write("gone.txt", "g", 0o644)
	f.write("dir/moved.txt", "m", 0o644)
	run := f.w.BeginRun(sid, f.wt)
	f.write("edit.txt", "v2-longer", 0o644)
	f.write("new/a.txt", "a", 0o644)
	os.Remove(filepath.Join(f.wt, "gone.txt"))
	os.Rename(filepath.Join(f.wt, "dir"), filepath.Join(f.wt, "dir2"))
	f.write(".git/index", "x", 0o644)
	f.write(tmpPrefix+"1", "x", 0o644)
	run.Finish(context.Background(), f.rec)
	all := changesOf(t, f)
	if len(all) != 1 {
		t.Fatalf("events = %d", len(all))
	}
	got := map[string]string{}
	for _, c := range all[0] {
		got[c.Path] = c.Rev
	}
	want := map[string]string{
		"edit.txt": Rev([]byte("v2-longer")), "new/a.txt": Rev([]byte("a")), "gone.txt": "",
		"dir/moved.txt": "", "dir2/moved.txt": Rev([]byte("m")),
	}
	if len(got) != len(want) {
		t.Fatalf("got %v", got)
	}
	for k, v := range want {
		if got[k] != v {
			t.Errorf("%s = %q, want %q", k, got[k], v)
		}
	}
	if len(f.w.sessions) != 0 {
		t.Fatal("session watch should be released")
	}
}

func TestWatcherNoChangeNoEvent(t *testing.T) {
	f := newFixture(t)
	f.write("a.txt", "a", 0o644)
	f.w.BeginRun(sid, f.wt).Finish(context.Background(), f.rec)
	if len(changesOf(t, f)) != 0 {
		t.Fatal("no event expected")
	}
	// 消して作り直して消したら、最後の削除だけ
	run := f.w.BeginRun(sid, f.wt)
	os.Remove(filepath.Join(f.wt, "a.txt"))
	f.write("a.txt", "b", 0o644)
	os.Remove(filepath.Join(f.wt, "a.txt"))
	run.Finish(context.Background(), f.rec)
	all := changesOf(t, f)
	if len(all) != 1 || len(all[0]) != 1 || all[0][0].Rev != "" {
		t.Fatal(all)
	}
}

func TestOverlappingRunsShareBaselineAndSuppressSelfSave(t *testing.T) {
	f := newFixture(t)
	ctx := context.Background()
	f.write("a.txt", "v1", 0o644)
	r1 := f.w.BeginRun(sid, f.wt)
	r2 := f.w.BeginRun(sid, f.wt)
	if f.w.sessions[sid].active != 2 {
		t.Fatal("runs should share the watch")
	}
	f.write("one.txt", "1", 0o644)
	// 自分の保存は file.changed に出さない
	if err := f.s.Save(ctx, protocol.FileSave{SessionID: sid, Path: "a.txt", BaseRev: Rev([]byte("v1")), Content: "saved"}); err != nil {
		t.Fatal(err)
	}
	r1.Finish(ctx, f.rec)
	f.write("two.txt", "2", 0o644)
	r2.Finish(ctx, f.rec)
	r2.Finish(ctx, f.rec) // 2 回目は何もしない
	all := changesOf(t, f)
	if len(all) != 2 || len(all[0]) != 1 || all[0][0].Path != "one.txt" || len(all[1]) != 1 || all[1][0].Path != "two.txt" {
		t.Fatalf("events = %v", all)
	}
	if len(f.w.sessions) != 0 {
		t.Fatal("released")
	}
}

func TestWatcherDoesNotFollowSymlinksOutside(t *testing.T) {
	f := newFixture(t)
	outside := t.TempDir()
	os.Symlink(outside, filepath.Join(f.wt, "out"))
	run := f.w.BeginRun(sid, f.wt)
	os.WriteFile(filepath.Join(outside, "x"), []byte("x"), 0o644)
	run.Finish(context.Background(), f.rec)
	if len(changesOf(t, f)) != 0 {
		t.Fatal("changes outside the worktree must not be reported")
	}
}

func TestFinishWithoutOutOnlyReleases(t *testing.T) {
	f := newFixture(t)
	run := f.w.BeginRun(sid, f.wt)
	f.write("x", "x", 0o644)
	run.Finish(context.Background(), nil)
	if len(changesOf(t, f)) != 0 || len(f.w.sessions) != 0 {
		t.Fatal("nil out should only release")
	}
	if f.w.BeginRun(sid, filepath.Join(f.wt, "missing")) != nil {
		t.Fatal("missing worktree gives nil")
	}
}
