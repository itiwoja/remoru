package store

import (
	"bytes"
	"database/sql"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/itiwoja/remoru/internal/protocol"
)

// rawExec は外部キーを切った別の接続で SQL を当てる（壊れた DB を作るため）。
func rawExec(t *testing.T, path string, stmts ...string) {
	t.Helper()
	db, err := sql.Open("sqlite", "file:"+path+"?_pragma=foreign_keys(0)&_pragma=busy_timeout(5000)")
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	for _, q := range stmts {
		if _, err := db.Exec(q); err != nil {
			t.Fatalf("%s: %v", q, err)
		}
	}
}

func openRO(t *testing.T, path string) *Store {
	t.Helper()
	s, err := OpenReadOnly(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { s.Close() })
	return s
}

func TestOpenReadOnlyRefusesWritesAndMissingFiles(t *testing.T) {
	s, path := openTemp(t)
	seedRepo(t, s, "r1")
	ro := openRO(t, path)
	if _, err := ro.ListRepos(ctx); err != nil {
		t.Fatal(err)
	}
	if err := ro.PutRepo(ctx, Repo{ID: "r2", Name: "r2", CloneState: protocol.RepoStatusReady}); !errors.Is(err, ErrReadOnly) {
		t.Fatalf("write err = %v", err)
	}
	// 読み取りの接続でも SQL で書けない
	if _, err := ro.r.Exec(`DELETE FROM repos`); err == nil {
		t.Fatal("mode=ro で書けてしまった")
	}
	missing := filepath.Join(t.TempDir(), "none.db")
	if _, err := OpenReadOnly(ctx, missing); err == nil {
		t.Fatal("無いファイルを開けてしまった")
	}
	if _, err := os.Stat(missing); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("無いファイルを作ってしまった")
	}
}

func TestOpenReadOnlyChecksSchemaVersion(t *testing.T) {
	_, path := openTemp(t)
	rawExec(t, path, `PRAGMA user_version = 99`)
	if _, err := OpenReadOnly(ctx, path); !errors.Is(err, ErrNewerSchema) {
		t.Fatalf("newer: %v", err)
	}
	empty := filepath.Join(t.TempDir(), "empty.db")
	rawExec(t, empty, `CREATE TABLE x (a)`)
	if _, err := OpenReadOnly(ctx, empty); !errors.Is(err, ErrNotRemoruDB) {
		t.Fatalf("not remoru: %v", err)
	}
}

func TestReadOnlyReadsWhileWriterHoldsTransaction(t *testing.T) {
	s, path := openTemp(t)
	seedRepo(t, s, "r1")
	tx, err := s.w.Begin()
	if err != nil {
		t.Fatal(err)
	}
	defer tx.Rollback()
	if _, err := tx.Exec(`INSERT INTO repos (id, name, remote_url, path, clone_state, created_at) VALUES ('r2', 'r2', '', '', 'ready', 1)`); err != nil {
		t.Fatal(err)
	}
	ro := openRO(t, path)
	repos := must(ro.ListRepos(ctx))
	if len(repos) != 1 {
		t.Fatalf("書き込み途中の行が見えた: %+v", repos)
	}
}

func TestVacuumIntoWritesConsistentCopy(t *testing.T) {
	s, path := openTemp(t)
	seedRepo(t, s, "r1")
	must(s.CreateSession(ctx, "r1", "main", "s1", "/wt", 10))
	ro := openRO(t, path)
	dest := filepath.Join(t.TempDir(), "copy.db")
	if err := os.WriteFile(dest, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	if err := ro.VacuumInto(ctx, dest); err != nil {
		t.Fatal(err)
	}
	if fi := must(os.Stat(dest)); fi.Mode().Perm() != 0o600 {
		t.Fatalf("mode = %v", fi.Mode())
	}
	cp := openRO(t, dest)
	if got := must(cp.GetSession(ctx, "s1")); got.Branch != "main" {
		t.Fatalf("copy = %+v", got)
	}
	// 空でないファイルには書かない
	if err := ro.VacuumInto(ctx, dest); err == nil {
		t.Fatal("既にある DB に上書きできてしまった")
	}
}

func TestVerifyCleanDBHasNoProblems(t *testing.T) {
	s, path := openTemp(t)
	seedRepo(t, s, "r1")
	must(s.CreateSession(ctx, "r1", "main", "s1", "/wt", 10))
	seedSessionData(t, s, "s1")
	m := must(s.AppendMessage(ctx, "s1", shellMsg("yes", protocol.HistStatusComplete, 30)))
	for i := range ShellMaxChunks + 3 {
		must(s.AppendShellOutput(ctx, "s1", m.Seq, bytes.Repeat([]byte{byte(i)}, ShellChunkSize)))
	}
	must(s.AppendShellOutput(ctx, "s1", m.Seq, []byte("tail")))
	must(s.AppendMessage(ctx, "s1", shellMsg("true", protocol.HistStatusComplete, 40))) // 出力なし
	if err := s.SaveHostConfig(ctx, HostConfig{ReposRoot: ptr("/r"), InstallDone: true}); err != nil {
		t.Fatal(err)
	}
	if got := must(openRO(t, path).Verify(ctx)); len(got) != 0 {
		t.Fatalf("problems = %q", got)
	}
}

func TestVerifyReportsEachProblem(t *testing.T) {
	s, path := openTemp(t)
	seedRepo(t, s, "r1")
	must(s.CreateSession(ctx, "r1", "main", "s1", "/wt", 10))
	m := must(s.AppendMessage(ctx, "s1", shellMsg("ls", protocol.HistStatusComplete, 20)))
	must(s.AppendShellOutput(ctx, "s1", m.Seq, []byte("abc")))
	c := must(s.AppendMessage(ctx, "s1", chat(protocol.HistRoleAssistant, "", protocol.HistStatusComplete, 30)))
	must(s.AppendPart(ctx, "s1", c.Seq, protocol.Part{Kind: protocol.PartKindText, Text: "x"}))
	rawExec(t, path,
		`INSERT INTO sessions (id, repo_id, branch, worktree_path, created_at, last_activity_at) VALUES ('s2', 'gone', 'b', '/x', 1, 1)`,
		`INSERT INTO messages (session_id, seq, role, kind, status, created_at) VALUES ('nosess', 1, 'user', 'chat', 'complete', 1)`,
		`INSERT INTO parts (session_id, seq, part_no, kind, data) VALUES ('s1', 77, 0, 'text', '{}')`,
		`INSERT INTO shell_chunks (session_id, seq, chunk_no, data) VALUES ('s1', 78, 0, x'00')`,
		`INSERT INTO messages (session_id, seq, role, kind, status, created_at) VALUES ('s1', 50, 'user', 'chat', 'complete', 1)`,
		`UPDATE parts SET data = '{broken' WHERE session_id = 's1' AND seq = 2`,
		`UPDATE sessions SET harness_sessions = 'nope' WHERE id = 's1'`,
		`INSERT INTO journal (type, data, created_at) VALUES ('x', '[', 1)`,
		`INSERT INTO config (name, value) VALUES ('repos_root', 'unquoted')`,
		`UPDATE messages SET output_bytes = 4 WHERE session_id = 's1' AND seq = 1`,
	)
	got := must(openRO(t, path).Verify(ctx))
	want := []string{
		"sessions/s2: repos がありません",
		"messages/nosess/1: sessions がありません",
		"parts/s1/77/0: messages がありません",
		"shell_chunks/s1/78/0: messages がありません",
		"messages/s1/50: last_seq を超えています",
		"sessions/s1: harness_sessions: JSON が不正です",
		"parts/s1/2/0: JSON が不正です",
		"journal/1: JSON が不正です",
		"config/repos_root: JSON が不正です",
		"shell_chunks/s1/1: 出力チャンクが不整合です",
	}
	for _, w := range want {
		if !slices.Contains(got, w) {
			t.Errorf("missing %q in\n%s", w, strings.Join(got, "\n"))
		}
	}
	// 名指しした参照切れは foreign_key_check で重ねて出さない
	for _, g := range got {
		if strings.Contains(g, "参照が切れています") {
			t.Errorf("duplicate: %q", g)
		}
	}
}

func TestVerifyChunkRules(t *testing.T) {
	cases := []struct {
		name      string
		bytes     string // output_bytes（NULL なら空）
		truncated string
		chunks    []string // `chunk_no:大きさ`
		ok        bool
	}{
		{"出力なし", "0", "0", nil, true},
		{"1 チャンク", "3", "0", []string{"0:3"}, true},
		{"合計が違う", "4", "0", []string{"0:3"}, false},
		{"0 から始まらない", "3", "0", []string{"1:3"}, false},
		{"番号が飛ぶ", "65539", "0", []string{"0:65536", "2:3"}, false},
		{"途中が 64KB でない", "6", "0", []string{"0:3", "1:3"}, false},
		{"空のチャンク", "0", "0", []string{"0:0"}, false},
		{"output_bytes が無いのにチャンク", "", "", []string{"0:3"}, false},
		{"切り詰めなのに 160 個でない", "131072", "1", []string{"1:65536"}, false},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			s, path := openTemp(t)
			seedRepo(t, s, "r1")
			must(s.CreateSession(ctx, "r1", "main", "s1", "/wt", 10))
			must(s.AppendMessage(ctx, "s1", shellMsg("x", protocol.HistStatusComplete, 20)))
			ob, tr := "NULL", "NULL"
			if c.bytes != "" {
				ob, tr = c.bytes, c.truncated
			}
			stmts := []string{`UPDATE messages SET output_bytes = ` + ob + `, output_truncated = ` + tr}
			for _, ch := range c.chunks {
				no, size, _ := strings.Cut(ch, ":")
				stmts = append(stmts, `INSERT INTO shell_chunks (session_id, seq, chunk_no, data) VALUES ('s1', 1, `+no+`, zeroblob(`+size+`))`)
			}
			rawExec(t, path, stmts...)
			got := must(openRO(t, path).Verify(ctx))
			if (len(got) == 0) != c.ok {
				t.Fatalf("ok=%v problems=%q", c.ok, got)
			}
		})
	}
}

// memExport は export の書き先をメモリに持つ。
type memExport struct {
	files map[string]string
	order []string
}

type memFile struct {
	m    *memExport
	rel  string
	buf  bytes.Buffer
	done bool
}

func (f *memFile) Write(p []byte) (int, error) { return f.buf.Write(p) }
func (f *memFile) Commit() error {
	f.m.files[f.rel] = f.buf.String()
	f.m.order = append(f.m.order, f.rel)
	return nil
}
func (f *memFile) Abort() {}

func (m *memExport) create(rel string) (ExportFile, error) {
	return &memFile{m: m, rel: rel}, nil
}

func TestExportWritesOneMarkdownPerThread(t *testing.T) {
	s, path := openTemp(t)
	seedRepo(t, s, "r1")
	must(s.CreateSession(ctx, "r1", "feat/x", "s1", "/wt", 0))
	must(s.CreateSession(ctx, "r1", "feat_x", "s2", "/wt2", 0))
	must(s.AppendMessage(ctx, "s1", chat(protocol.HistRoleUser, "こんにちは", protocol.HistStatusComplete, 1000)))
	a := must(s.AppendMessage(ctx, "s1", chat(protocol.HistRoleAssistant, "", protocol.HistStatusComplete, 2000)))
	must(s.AppendPart(ctx, "s1", a.Seq, protocol.Part{Kind: protocol.PartKindText, Text: "返事"}))
	must(s.AppendPart(ctx, "s1", a.Seq, protocol.Part{Kind: protocol.PartKindTool, ToolID: "t", Name: "bash", Summary: "ls", State: protocol.ToolStateDone}))
	must(s.AppendPart(ctx, "s1", a.Seq, protocol.Part{Kind: protocol.PartKindFileEdit, Path: "a.go", Added: 3, Removed: 1}))
	must(s.AppendPart(ctx, "s1", a.Seq, protocol.Part{Kind: protocol.PartKindCompaction, Reason: protocol.CompactionThreshold, Summary: "これまでの要約"}))
	sh := must(s.AppendMessage(ctx, "s1", shellMsg("printf", protocol.HistStatusComplete, 3000)))
	// 「あ」(e3 81 82) をチャンクの間で割る。次のメッセージとはつなげない
	must(s.AppendShellOutput(ctx, "s1", sh.Seq, append(bytes.Repeat([]byte("x"), ShellChunkSize-1), 0xe3)))
	must(s.AppendShellOutput(ctx, "s1", sh.Seq, []byte{0x81, 0x82, '\n', '`', '`', '`', '\n', 0xe3}))
	sh2 := must(s.AppendMessage(ctx, "s1", shellMsg("next", protocol.HistStatusComplete, 4000)))
	must(s.AppendShellOutput(ctx, "s1", sh2.Seq, []byte{0x81, 0x82}))

	m := &memExport{files: map[string]string{}}
	n, err := openRO(t, path).Export(ctx, m.create)
	if err != nil || n != 2 {
		t.Fatalf("n=%d err=%v", n, err)
	}
	if !slices.Equal(m.order, []string{"r1/feat_x.md", "r1/feat_x-1.md"}) {
		t.Fatalf("files = %q", m.order)
	}
	md := m.files["r1/feat_x.md"]
	for _, want := range []string{
		"# r1 / feat/x\n",
		"作成日時: 1970-01-01 00:00:00 UTC",
		"## 1 · user · chat · pi / m · complete · 1970-01-01 00:00:01 UTC\n\nこんにちは\n",
		"\n返事\n",
		"\n- bash: ls（done）\n",
		"\n- a.go +3 -1\n",
		"\n（会話を要約しました: threshold）\n\nこれまでの要約\n",
		"## 3 · user · shell · complete · 1970-01-01 00:00:03 UTC\n",
		"    $ printf\n",
		"xxあ\n    ```\n    �\n",
		"    $ next\n\n    ��\n",
	} {
		if !strings.Contains(md, want) {
			t.Errorf("missing %q in\n%s", want, strings.ReplaceAll(md, strings.Repeat("x", 1000), "x…"))
		}
	}
}

func TestExportNamesAreSafeAndBounded(t *testing.T) {
	if got := safeSegment("..", exportDirMax); got != "_" {
		t.Fatal(got)
	}
	if got := safeSegment("", exportDirMax); got != "_" {
		t.Fatal(got)
	}
	if got := safeSegment("a/b\\c:d\x00", exportDirMax); got != "a_b_c_d_" {
		t.Fatal(got)
	}
	long := strings.Repeat("あ", 200) // 600 バイト
	got := safeSegment(long, exportStemMax)
	if len(got) > exportStemMax || !strings.HasPrefix(got, "あ") {
		t.Fatalf("len=%d %q", len(got), got)
	}
	if got[len(got)-9] != '-' {
		t.Fatalf("hash suffix: %q", got[len(got)-12:])
	}
	if strings.ToValidUTF8(got, "") != got {
		t.Fatal("UTF-8 の途中で切った")
	}
	if safeSegment(long+"x", exportStemMax) == got {
		t.Fatal("違う名前が同じになった")
	}
}
