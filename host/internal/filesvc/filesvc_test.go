package filesvc

import (
	"context"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/host/internal/dispatch/dispatchtest"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

type fixture struct {
	t   *testing.T
	s   *Service
	w   *Watcher
	dc  *dispatch.Context
	rec *dispatchtest.Recorder
	wt  string
}

const sid = "01S"

func newFixture(t *testing.T) *fixture {
	dc, rec := dispatchtest.Setup(t)
	ctx := context.Background()
	wt := t.TempDir()
	dc.Store.PutRepo(ctx, store.Repo{ID: "01R", Name: "r", Path: wt, CloneState: protocol.RepoStatusReady, DefaultHarness: protocol.HarnessKindPi})
	dc.Store.CreateSession(ctx, "01R", "main", sid, wt, 0)
	w := NewWatcher()
	dc.Watcher = w
	return &fixture{t: t, s: New(dc, w), w: w, dc: dc, rec: rec, wt: wt}
}

func (f *fixture) write(rel, content string, mode os.FileMode) {
	f.t.Helper()
	p := filepath.Join(f.wt, rel)
	os.MkdirAll(filepath.Dir(p), 0o755)
	if err := os.WriteFile(p, []byte(content), mode); err != nil {
		f.t.Fatal(err)
	}
}

func code(err error) protocol.ErrorCode {
	if fe, ok := err.(*Error); ok {
		return fe.Code
	}
	if err != nil {
		return "OTHER:" + protocol.ErrorCode(err.Error())
	}
	return ""
}

func TestListIsOneLevelSortedAndSkipsGit(t *testing.T) {
	f := newFixture(t)
	ctx := context.Background()
	f.write("b.txt", "b", 0o644)
	f.write("a.txt", "a", 0o644)
	f.write("zdir/x", "x", 0o644)
	f.write("adir/y", "y", 0o644)
	f.write(".git/HEAD", "ref", 0o644)
	f.write(tmpPrefix+"x", "tmp", 0o644)
	os.Symlink("a.txt", filepath.Join(f.wt, "link-in"))
	os.Symlink("adir", filepath.Join(f.wt, "link-dir"))
	os.Symlink(t.TempDir(), filepath.Join(f.wt, "link-out"))
	os.Symlink("missing", filepath.Join(f.wt, "link-dangling"))
	r, err := f.s.List(ctx, protocol.FileList{SessionID: sid, Path: ""})
	if err != nil {
		t.Fatal(err)
	}
	var got []string
	for _, e := range r.Entries {
		got = append(got, string(e.Kind)+":"+e.Name)
	}
	want := "dir:adir,dir:link-dir,dir:zdir,file:a.txt,file:b.txt,file:link-in"
	if strings.Join(got, ",") != want {
		t.Fatalf("got %v", got)
	}
	sub, err := f.s.List(ctx, protocol.FileList{SessionID: sid, Path: "./adir/"})
	if err != nil || len(sub.Entries) != 1 || sub.Entries[0].Name != "y" {
		t.Fatal(sub, err)
	}
	if _, err := f.s.List(ctx, protocol.FileList{SessionID: sid, Path: "missing"}); code(err) != protocol.ErrorCodeNotFound {
		t.Fatal(err)
	}
	if _, err := f.s.List(ctx, protocol.FileList{SessionID: sid, Path: "a.txt"}); code(err) != protocol.ErrorCodeInvalidParam {
		t.Fatal(err)
	}
	if _, err := f.s.List(ctx, protocol.FileList{SessionID: sid, Path: "link-out"}); code(err) != protocol.ErrorCodeInvalidParam {
		t.Fatal(err)
	}
	if _, err := f.s.List(ctx, protocol.FileList{SessionID: "nope"}); code(err) != protocol.ErrorCodeNotFound {
		t.Fatal(err)
	}
	empty := t.TempDir()
	f.dc.Store.CreateSession(ctx, "01R", "e", "01E", empty, 0)
	if r, err := f.s.List(ctx, protocol.FileList{SessionID: "01E"}); err != nil || r.Entries == nil {
		t.Fatal("empty dir must give an empty list, not null", err)
	}
}

func TestReadTextAndRev(t *testing.T) {
	f := newFixture(t)
	ctx := context.Background()
	f.write("dir/a.txt", "こんにちは\n", 0o644)
	f.write("empty", "", 0o644)
	r, err := f.s.Read(ctx, protocol.FileRead{SessionID: sid, Path: "./dir//a.txt"})
	if err != nil || r.Content != "こんにちは\n" || r.Path != "dir/a.txt" || r.Rev != Rev([]byte("こんにちは\n")) || len(r.Rev) != 64 {
		t.Fatal(r, err)
	}
	if r, err := f.s.Read(ctx, protocol.FileRead{SessionID: sid, Path: "empty"}); err != nil || r.Content != "" || r.Rev != Rev(nil) {
		t.Fatal(r, err)
	}
}

func TestReadLimitsAndBinary(t *testing.T) {
	f := newFixture(t)
	ctx := context.Background()
	f.write("max", strings.Repeat("a", MaxFileSize), 0o644)
	f.write("over", strings.Repeat("a", MaxFileSize+1), 0o644)
	f.write("nul", "a\x00b", 0o644)
	f.write("latin1", "\xff\xfe", 0o644)
	os.Mkdir(filepath.Join(f.wt, "d"), 0o755)
	if _, err := f.s.Read(ctx, protocol.FileRead{SessionID: sid, Path: "max"}); err != nil {
		t.Fatal(err)
	}
	for _, p := range []string{"over", "nul", "latin1", "d", ""} {
		if _, err := f.s.Read(ctx, protocol.FileRead{SessionID: sid, Path: p}); code(err) != protocol.ErrorCodeInvalidParam {
			t.Errorf("%s: %v", p, err)
		}
	}
	if _, err := f.s.Read(ctx, protocol.FileRead{SessionID: sid, Path: "missing"}); code(err) != protocol.ErrorCodeNotFound {
		t.Fatal(err)
	}
}

func TestPathTraversalAndOutsideSymlinks(t *testing.T) {
	f := newFixture(t)
	ctx := context.Background()
	outside := t.TempDir()
	os.WriteFile(filepath.Join(outside, "secret"), []byte("secret"), 0o644)
	os.Symlink(outside, filepath.Join(f.wt, "out"))
	os.Symlink(filepath.Join(outside, "secret"), filepath.Join(f.wt, "secret-link"))
	for _, p := range []string{"../x", "/etc/passwd", "a/../../x", "out/secret", "secret-link", "a\x00b"} {
		if _, err := f.s.Read(ctx, protocol.FileRead{SessionID: sid, Path: p}); code(err) != protocol.ErrorCodeInvalidParam {
			t.Errorf("read %q: %v", p, err)
		}
		if err := f.s.Save(ctx, protocol.FileSave{SessionID: sid, Path: p, Content: "x"}); code(err) != protocol.ErrorCodeInvalidParam {
			t.Errorf("save %q: %v", p, err)
		}
	}
	if b, _ := os.ReadFile(filepath.Join(outside, "secret")); string(b) != "secret" {
		t.Fatal("outside file was modified")
	}
	ents, _ := os.ReadDir(outside)
	if len(ents) != 1 {
		t.Fatalf("files written outside: %v", ents)
	}
}

func TestSaveConflictAndPermissions(t *testing.T) {
	f := newFixture(t)
	ctx := context.Background()
	f.write("a.sh", "v1", 0o755)
	r, _ := f.s.Read(ctx, protocol.FileRead{SessionID: sid, Path: "a.sh"})
	if err := f.s.Save(ctx, protocol.FileSave{SessionID: sid, Path: "a.sh", BaseRev: r.Rev, Content: "v2"}); err != nil {
		t.Fatal(err)
	}
	fi, _ := os.Stat(filepath.Join(f.wt, "a.sh"))
	if fi.Mode().Perm() != 0o755 {
		t.Fatalf("mode = %v", fi.Mode().Perm())
	}
	// 古い baseRev は衝突（今の内容つき）。送り直しても二重に書かない
	err := f.s.Save(ctx, protocol.FileSave{SessionID: sid, Path: "a.sh", BaseRev: r.Rev, Content: "v3"})
	fe, ok := err.(*Error)
	if !ok || fe.Code != protocol.ErrorCodeFileConflict {
		t.Fatal(err)
	}
	d := fe.Details.(protocol.FileConflictDetails)
	if d.CurrentContent != "v2" || d.CurrentRev != Rev([]byte("v2")) {
		t.Fatal(d)
	}
	// 新規は 0600。既にあれば衝突
	if err := f.s.Save(ctx, protocol.FileSave{SessionID: sid, Path: "new.txt", Content: "n"}); err != nil {
		t.Fatal(err)
	}
	fi, _ = os.Stat(filepath.Join(f.wt, "new.txt"))
	if fi.Mode().Perm() != 0o600 {
		t.Fatalf("new mode = %v", fi.Mode().Perm())
	}
	if err := f.s.Save(ctx, protocol.FileSave{SessionID: sid, Path: "new.txt", Content: "again"}); code(err) != protocol.ErrorCodeFileConflict {
		t.Fatal(err)
	}
	if err := f.s.Save(ctx, protocol.FileSave{SessionID: sid, Path: "gone.txt", BaseRev: "abc", Content: "x"}); code(err) != protocol.ErrorCodeNotFound {
		t.Fatal(err)
	}
	if err := f.s.Save(ctx, protocol.FileSave{SessionID: sid, Path: "nodir/x.txt", Content: "x"}); code(err) != protocol.ErrorCodeNotFound {
		t.Fatal(err)
	}
	if err := f.s.Save(ctx, protocol.FileSave{SessionID: sid, Path: "x", Content: strings.Repeat("a", MaxFileSize+1)}); code(err) != protocol.ErrorCodeInvalidParam {
		t.Fatal(err)
	}
	if err := f.s.Save(ctx, protocol.FileSave{SessionID: sid, Path: "x", Content: "a\x00"}); code(err) != protocol.ErrorCodeInvalidParam {
		t.Fatal(err)
	}
	os.Mkdir(filepath.Join(f.wt, "d"), 0o755)
	if err := f.s.Save(ctx, protocol.FileSave{SessionID: sid, Path: "d", Content: "x"}); code(err) != protocol.ErrorCodeInvalidParam {
		t.Fatal(err)
	}
	assertNoTmp(t, f.wt)
}

func TestSaveThroughInsideSymlinkWritesTarget(t *testing.T) {
	f := newFixture(t)
	ctx := context.Background()
	f.write("real.txt", "v1", 0o644)
	os.Symlink("real.txt", filepath.Join(f.wt, "alias"))
	r, err := f.s.Read(ctx, protocol.FileRead{SessionID: sid, Path: "alias"})
	if err != nil {
		t.Fatal(err)
	}
	if err := f.s.Save(ctx, protocol.FileSave{SessionID: sid, Path: "alias", BaseRev: r.Rev, Content: "v2"}); err != nil {
		t.Fatal(err)
	}
	if fi, _ := os.Lstat(filepath.Join(f.wt, "alias")); fi.Mode()&os.ModeSymlink == 0 {
		t.Fatal("symlink must stay a symlink")
	}
	if b, _ := os.ReadFile(filepath.Join(f.wt, "real.txt")); string(b) != "v2" {
		t.Fatal(string(b))
	}
}

func TestSaveDetectsExternalUpdateBeforeCommit(t *testing.T) {
	f := newFixture(t)
	ctx := context.Background()
	f.write("a.txt", "v1", 0o644)
	r, _ := f.s.Read(ctx, protocol.FileRead{SessionID: sid, Path: "a.txt"})
	root, _ := os.OpenRoot(f.wt)
	defer root.Close()
	err := f.s.save(root, sid, "a.txt", "a.txt", r.Rev, "mine", saveHooks{beforeCommit: func() {
		os.WriteFile(filepath.Join(f.wt, "a.txt"), []byte("theirs"), 0o644)
	}})
	if code(err) != protocol.ErrorCodeFileConflict {
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(filepath.Join(f.wt, "a.txt")); string(b) != "theirs" {
		t.Fatal(string(b))
	}
	// 新規作成と外での作成の競合
	err = f.s.save(root, sid, "b.txt", "b.txt", "", "mine", saveHooks{beforeCommit: func() {
		os.WriteFile(filepath.Join(f.wt, "b.txt"), []byte("theirs"), 0o644)
	}})
	if code(err) != protocol.ErrorCodeFileConflict {
		t.Fatal(err)
	}
	assertNoTmp(t, f.wt)
}

func TestTempFilePermissionsSetBeforeBody(t *testing.T) {
	f := newFixture(t)
	f.write("a.sh", "v1", 0o751)
	root, _ := os.OpenRoot(f.wt)
	defer root.Close()
	var seen os.FileMode
	err := f.s.save(root, sid, "a.sh", "a.sh", Rev([]byte("v1")), "v2", saveHooks{beforeCommit: func() {
		ents, _ := os.ReadDir(f.wt)
		for _, e := range ents {
			if strings.HasPrefix(e.Name(), tmpPrefix) {
				fi, _ := e.Info()
				seen = fi.Mode().Perm()
			}
		}
	}})
	if err != nil || seen != 0o751 {
		t.Fatal(err, seen)
	}
}

func assertNoTmp(t *testing.T, dir string) {
	t.Helper()
	filepath.WalkDir(dir, func(p string, d os.DirEntry, err error) error {
		if err == nil && strings.HasPrefix(d.Name(), tmpPrefix) {
			t.Errorf("temp file left: %s", p)
		}
		return nil
	})
}

func TestHandleRoundTrip(t *testing.T) {
	f := newFixture(t)
	f.write("a.txt", "v1", 0o644)
	ctx := context.Background()
	req := dispatchtest.Req("file.read", protocol.FileRead{SessionID: sid, Path: "a.txt"})
	f.s.Handle(ctx, req)
	r, _ := f.rec.Reply(req.ID)
	read := dispatchtest.Decode[protocol.FileReadResponse](t, r)
	req = dispatchtest.Req("file.save", protocol.FileSave{SessionID: sid, Path: "a.txt", BaseRev: "stale", Content: "x"})
	f.s.Handle(ctx, req)
	r, _ = f.rec.Reply(req.ID)
	if r.Error == nil || r.Error.Code != protocol.ErrorCodeFileConflict {
		t.Fatal(r.Error)
	}
	var d protocol.FileConflictDetails
	json.Unmarshal(r.Error.Details, &d)
	if d.CurrentRev != read.Rev || d.CurrentContent != "v1" {
		t.Fatal(d)
	}
	req = dispatchtest.Req("file.save", protocol.FileSave{SessionID: sid, Path: "a.txt", BaseRev: read.Rev, Content: "v2"})
	f.s.Handle(ctx, req)
	if r, _ = f.rec.Reply(req.ID); r.Error != nil || (len(r.Data) != 0 && string(r.Data) != "null") {
		t.Fatalf("%+v %s", r.Error, r.Data)
	}
	req = dispatchtest.Req("file.nope", nil)
	f.s.Handle(ctx, req)
	if r, _ = f.rec.Reply(req.ID); r.Error == nil {
		t.Fatal("unknown type")
	}
}
