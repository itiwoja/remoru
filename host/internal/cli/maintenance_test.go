package cli

import (
	"bytes"
	"context"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

var ctx = context.Background()

// seededDataDir は repo・session・メッセージが入った DB のあるデータディレクトリを作る。
// 返す store は開いたまま（serve の稼働中に相当）。
func seededDataDir(t *testing.T) (string, *store.Store) {
	t.Helper()
	dir := t.TempDir()
	st, err := store.Open(ctx, filepath.Join(dir, DBFileName))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { st.Close() })
	if err := st.PutRepo(ctx, store.Repo{ID: "r1", Name: "repo", RemoteURL: "u", Path: "/p", CloneState: protocol.RepoStatusReady, CreatedAt: 1}); err != nil {
		t.Fatal(err)
	}
	if _, err := st.CreateSession(ctx, "r1", "main", "s1", "/wt", 1); err != nil {
		t.Fatal(err)
	}
	if _, err := st.AppendMessage(ctx, "s1", store.NewMessage{Role: protocol.HistRoleUser, Kind: protocol.HistKindChat,
		Content: "hello", Status: protocol.HistStatusComplete, CreatedAt: 2}); err != nil {
		t.Fatal(err)
	}
	return dir, st
}

type cmdResult struct {
	code           int
	stdout, stderr string
}

func runMaint(t *testing.T, dataDir string, f func(env Env, stdout, stderr *bytes.Buffer) int) cmdResult {
	t.Helper()
	var out, errb bytes.Buffer
	code := f(envOf(map[string]string{EnvDataDir: dataDir}), &out, &errb)
	return cmdResult{code, out.String(), errb.String()}
}

func fixedNow() time.Time { return time.Date(2026, 12, 13, 15, 4, 5, 0, time.Local) }

func TestDumpWritesCopyWhileServeHoldsDB(t *testing.T) {
	dir, _ := seededDataDir(t)
	t.Chdir(t.TempDir())
	r := runMaint(t, dir, func(env Env, o, e *bytes.Buffer) int { return Dump(nil, env, fixedNow, o, e) })
	if r.code != 0 || strings.TrimSpace(r.stdout) != "remoru-20261213-150405.db" {
		t.Fatalf("%+v", r)
	}
	fi, err := os.Stat("remoru-20261213-150405.db")
	if err != nil || fi.Mode().Perm() != 0o600 {
		t.Fatal(fi, err)
	}
	cp, err := store.OpenReadOnly(ctx, "remoru-20261213-150405.db")
	if err != nil {
		t.Fatal(err)
	}
	defer cp.Close()
	if s, err := cp.GetSession(ctx, "s1"); err != nil || s.Branch != "main" {
		t.Fatal(s, err)
	}
	// 同じ名前にもう一度は書かない
	r = runMaint(t, dir, func(env Env, o, e *bytes.Buffer) int { return Dump(nil, env, fixedNow, o, e) })
	if r.code != 1 || !strings.Contains(r.stderr, "すでにあります") {
		t.Fatalf("%+v", r)
	}
}

func TestDumpRefusesExistingTargetsIncludingDBAndLinks(t *testing.T) {
	dir, _ := seededDataDir(t)
	db := filepath.Join(dir, DBFileName)
	before, _ := os.ReadFile(db)
	other := t.TempDir()
	link := filepath.Join(other, "link.db")
	os.Symlink(db, link)
	dangling := filepath.Join(other, "dangling.db")
	os.Symlink(filepath.Join(other, "nowhere.db"), dangling)
	empty := filepath.Join(other, "empty.db")
	os.WriteFile(empty, nil, 0o644)
	for _, target := range []string{db, link, dangling, empty} {
		r := runMaint(t, dir, func(env Env, o, e *bytes.Buffer) int { return Dump([]string{"--out", target}, env, fixedNow, o, e) })
		if r.code != 1 {
			t.Fatalf("%s: %+v", target, r)
		}
	}
	if after, _ := os.ReadFile(db); !bytes.Equal(before, after) {
		t.Fatal("DB が変わった")
	}
	if _, err := os.Lstat(filepath.Join(other, "nowhere.db")); err == nil {
		t.Fatal("リンクの先に書いた")
	}
	if b, _ := os.ReadFile(empty); len(b) != 0 {
		t.Fatal("既存の空ファイルに書いた")
	}
}

func TestMaintenanceWithoutDB(t *testing.T) {
	dir := t.TempDir()
	r := runMaint(t, dir, func(env Env, o, e *bytes.Buffer) int { return Verify(nil, env, o, e) })
	if r.code != 1 || !strings.Contains(r.stderr, "DB がありません") {
		t.Fatalf("%+v", r)
	}
	if _, err := os.Stat(filepath.Join(dir, DBFileName)); err == nil {
		t.Fatal("DB を作ってしまった")
	}
}

func TestVerifyExitCodes(t *testing.T) {
	dir, _ := seededDataDir(t)
	r := runMaint(t, dir, func(env Env, o, e *bytes.Buffer) int { return Verify(nil, env, o, e) })
	if r.code != 0 || r.stdout != "" {
		t.Fatalf("%+v", r)
	}
	r = runMaint(t, dir, func(env Env, o, e *bytes.Buffer) int { return Verify([]string{"x"}, env, o, e) })
	if r.code != 2 {
		t.Fatalf("%+v", r)
	}
}

func TestExportWritesThreadFiles(t *testing.T) {
	dir, _ := seededDataDir(t)
	out := filepath.Join(t.TempDir(), "out")
	r := runMaint(t, dir, func(env Env, o, e *bytes.Buffer) int { return Export([]string{"--out", out}, env, o, e) })
	if r.code != 0 || !strings.Contains(r.stderr, "1 件") {
		t.Fatalf("%+v", r)
	}
	b, err := os.ReadFile(filepath.Join(out, "repo", "main.md"))
	if err != nil || !strings.Contains(string(b), "hello") {
		t.Fatalf("%q %v", b, err)
	}
	// 2 回目は置き換える
	if r := runMaint(t, dir, func(env Env, o, e *bytes.Buffer) int { return Export([]string{"--out", out}, env, o, e) }); r.code != 0 {
		t.Fatalf("%+v", r)
	}
}

func TestExportRootRejectsLinksAndBadPaths(t *testing.T) {
	dir := t.TempDir()
	outside := t.TempDir()
	root, err := openExportRoot(dir)
	if err != nil {
		t.Fatal(err)
	}
	defer root.Close()
	write := func(rel, s string) error {
		f, err := root.Create(rel)
		if err != nil {
			return err
		}
		f.Write([]byte(s))
		return f.Commit()
	}
	for _, bad := range []string{"../x.md", "/abs.md", "", "a//b.md", "a/./b.md"} {
		if write(bad, "x") == nil {
			t.Errorf("%q accepted", bad)
		}
	}
	// 途中のディレクトリがリンク
	os.Symlink(outside, filepath.Join(dir, "repo"))
	if write("repo/main.md", "x") == nil {
		t.Fatal("リンクをたどった")
	}
	// 最後がリンクなら、先は触らずリンク自体を置き換える
	target := filepath.Join(outside, "t.md")
	os.WriteFile(target, []byte("keep"), 0o644)
	os.Mkdir(filepath.Join(dir, "d"), 0o755)
	os.Symlink(target, filepath.Join(dir, "d", "f.md"))
	if err := write("d/f.md", "new"); err != nil {
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(target); string(b) != "keep" {
		t.Fatal("リンクの先を書き換えた")
	}
	// ハードリンクの相手を切り詰めない
	victim := filepath.Join(dir, "victim")
	os.WriteFile(victim, []byte("precious"), 0o644)
	os.Link(victim, filepath.Join(dir, "a.md"))
	if err := write("a.md", "new"); err != nil {
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(victim); string(b) != "precious" {
		t.Fatal("ハードリンクの相手を書き換えた")
	}
	// FIFO でも詰まらず置き換える
	syscall.Mkfifo(filepath.Join(dir, "p.md"), 0o644)
	if err := write("p.md", "x"); err != nil {
		t.Fatal(err)
	}
	// Abort は一時ファイルを残さない
	f, err := root.Create("a.md")
	if err != nil {
		t.Fatal(err)
	}
	f.Write([]byte("half"))
	f.Abort()
	if b, _ := os.ReadFile(filepath.Join(dir, "a.md")); string(b) != "new" {
		t.Fatalf("a.md = %q", b)
	}
	ents, _ := os.ReadDir(dir)
	for _, e := range ents {
		if strings.HasPrefix(e.Name(), ".remoru-tmp.") {
			t.Fatalf("一時ファイルが残った: %s", e.Name())
		}
	}
	if ents, _ := os.ReadDir(outside); len(ents) != 1 {
		t.Fatalf("外に書いた: %v", ents)
	}
}

func TestExportRootSurvivesSwapAfterOpen(t *testing.T) {
	base := t.TempDir()
	outside := t.TempDir()
	out := filepath.Join(base, "out")
	root, err := openExportRoot(out)
	if err != nil {
		t.Fatal(err)
	}
	defer root.Close()
	moved := filepath.Join(base, "moved")
	os.Rename(out, moved)
	os.Symlink(outside, out)
	f, err := root.Create("repo/main.md")
	if err != nil {
		t.Fatal(err)
	}
	f.Write([]byte("x"))
	if err := f.Commit(); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(moved, "repo", "main.md")); err != nil {
		t.Fatal(err)
	}
	if ents, _ := os.ReadDir(outside); len(ents) != 0 {
		t.Fatal("差し替え先に書いた")
	}
}
