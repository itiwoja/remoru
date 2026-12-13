package store

import (
	"bytes"
	"context"
	"database/sql"
	"encoding/json/jsontext"
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"sync"
	"testing"

	"github.com/itiwoja/remoru/internal/protocol"
)

var ctx = context.Background()

func openTemp(t *testing.T) (*Store, string) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "remoru.db")
	s, err := Open(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { s.Close() })
	return s, path
}

// must はエラーなら panic する（テストは失敗として止まる）。複数の戻り値をそのまま受けられるようにしている。
func must[T any](v T, err error) T {
	if err != nil {
		panic(err)
	}
	return v
}

func ptr[T any](v T) *T { return &v }

func seedRepo(t *testing.T, s *Store, id string) {
	t.Helper()
	if err := s.PutRepo(ctx, Repo{ID: id, Name: id, RemoteURL: "https://example.com/" + id, Path: "/repos/" + id,
		CloneState: protocol.RepoStatusReady, CreatedAt: 1}); err != nil {
		t.Fatal(err)
	}
}

func chat(role protocol.HistRole, content string, st protocol.HistStatus, at int64) NewMessage {
	return NewMessage{Role: role, Kind: protocol.HistKindChat, Content: content, Harness: ptr(protocol.HarnessKindPi),
		Model: ptr("m"), Status: st, CreatedAt: at}
}

func shellMsg(cmd string, st protocol.HistStatus, at int64) NewMessage {
	return NewMessage{Role: protocol.HistRoleUser, Kind: protocol.HistKindShell, Content: cmd, Status: st, CreatedAt: at}
}

func TestNewFileIsPrivateAndSchemaIsLatest(t *testing.T) {
	s, path := openTemp(t)
	fi := must(os.Stat(path))
	if fi.Mode().Perm() != 0o600 {
		t.Fatalf("mode = %v", fi.Mode().Perm())
	}
	seedRepo(t, s, "r1") // 書き込んで -wal・-shm を作らせる
	for _, suffix := range []string{"-wal", "-shm"} {
		if fi := must(os.Stat(path + suffix)); fi.Mode().Perm() != 0o600 {
			t.Fatalf("%s mode = %v", suffix, fi.Mode().Perm())
		}
	}
	all := must(migrations())
	if v := must(s.SchemaVersion(ctx)); v != len(all) || v == 0 {
		t.Fatalf("schema version = %d, migrations = %d", v, len(all))
	}
	// 開き直しても版は変わらない
	s.Close()
	s2 := must(Open(ctx, path))
	defer s2.Close()
	if v := must(s2.SchemaVersion(ctx)); v != len(all) {
		t.Fatalf("schema version after reopen = %d", v)
	}
}

func TestNewerSchemaIsRejected(t *testing.T) {
	s, path := openTemp(t)
	if _, err := s.w.ExecContext(ctx, "PRAGMA user_version = 99"); err != nil {
		t.Fatal(err)
	}
	s.Close()
	if _, err := Open(ctx, path); !errors.Is(err, ErrNewerSchema) {
		t.Fatalf("err = %v", err)
	}
}

func TestMigrationRunsInTransaction(t *testing.T) {
	s, _ := openTemp(t)
	all := must(migrations())
	broken := append(append([]string{}, all...), "CREATE TABLE extra (x INTEGER); SELECT * FROM no_such_table;")
	if err := s.migrateWith(ctx, broken); err == nil {
		t.Fatal("broken migration must fail")
	}
	if v := must(s.SchemaVersion(ctx)); v != len(all) {
		t.Fatalf("version moved to %d", v)
	}
	var n int
	if err := s.w.QueryRowContext(ctx, `SELECT count(*) FROM sqlite_master WHERE name = 'extra'`).Scan(&n); err != nil || n != 0 {
		t.Fatalf("half-applied migration left table extra (n=%d, err=%v)", n, err)
	}
	good := append(append([]string{}, all...), "CREATE TABLE extra (x INTEGER);")
	if err := s.migrateWith(ctx, good); err != nil {
		t.Fatal(err)
	}
	if v := must(s.SchemaVersion(ctx)); v != len(all)+1 {
		t.Fatalf("version = %d", v)
	}
}

// otherHarness は既定（pi）と違う値が保存・読み出しされることを確かめるためだけの値。store は種類を検査しない
const otherHarness = protocol.HarnessKind("other")

func TestRepoAndSessionCRUD(t *testing.T) {
	s, _ := openTemp(t)
	seedRepo(t, s, "r1")
	seedRepo(t, s, "r2")

	r := must(s.UpdateRepoDefaultHarness(ctx, "r1", otherHarness))
	if r.DefaultHarness != otherHarness || r.CloneState != protocol.RepoStatusReady {
		t.Fatalf("repo = %+v", r)
	}
	r = must(s.UpdateRepoCloneState(ctx, "r1", protocol.RepoStatusFailed))
	if r.DefaultHarness != otherHarness || r.CloneState != protocol.RepoStatusFailed {
		t.Fatalf("other field changed: %+v", r)
	}
	if _, err := s.UpdateRepoCloneState(ctx, "nope", protocol.RepoStatusReady); !errors.Is(err, ErrNotFound) {
		t.Fatalf("err = %v", err)
	}
	if got := must(s.ListRepos(ctx)); len(got) != 2 || got[0].ID != "r1" {
		t.Fatalf("repos = %+v", got)
	}

	// 名前の一部が重なるブランチ（feat と feat/x）は別のワークツリー
	must(s.CreateSession(ctx, "r1", "feat", "s1", "/wt/feat", 10))
	must(s.CreateSession(ctx, "r1", "feat/x", "s2", "/wt/feat-x", 11))
	must(s.CreateSession(ctx, "r2", "feat", "s3", "/wt/r2", 12))

	var wte *WorktreeExistsError
	if _, err := s.CreateSession(ctx, "r1", "feat", "s9", "/x", 13); !errors.As(err, &wte) || wte.ExistingSessionID != "s1" {
		t.Fatalf("err = %v", err)
	}
	if _, err := s.CreateSession(ctx, "r1", "other", "s2", "/x", 13); !errors.Is(err, ErrSessionExists) {
		t.Fatalf("err = %v", err)
	}
	if _, err := s.CreateSession(ctx, "nope", "main", "s8", "/x", 13); !errors.Is(err, ErrNotFound) {
		t.Fatalf("err = %v", err)
	}

	got := must(s.ListSessions(ctx, "r1"))
	if len(got) != 2 || got[0].Branch != "feat" || got[1].Branch != "feat/x" {
		t.Fatalf("sessions = %+v", got)
	}
	if sess := must(s.GetSessionByBranch(ctx, "r2", "feat")); sess.ID != "s3" {
		t.Fatalf("session = %+v", sess)
	}
	if _, err := s.GetSession(ctx, "nope"); !errors.Is(err, ErrNotFound) {
		t.Fatalf("err = %v", err)
	}
}

func TestCompleteRepoClone(t *testing.T) {
	s, _ := openTemp(t)
	if err := s.PutRepo(ctx, Repo{ID: "r1", Name: "app", DefaultHarness: otherHarness, CloneState: protocol.RepoStatusCloning}); err != nil {
		t.Fatal(err)
	}
	repo, sess, err := s.CompleteRepoClone(ctx, "r1", "main", "s1", "/repos/app", 100)
	if err != nil {
		t.Fatal(err)
	}
	if repo.CloneState != protocol.RepoStatusReady || repo.DefaultHarness != otherHarness {
		t.Fatalf("repo = %+v", repo)
	}
	if sess.Branch != "main" || sess.LastSeq != 0 || sess.CreatedAt != 100 || len(sess.HarnessSessions) != 0 {
		t.Fatalf("session = %+v", sess)
	}
	// 2 回目は失敗し、clone_state はそのまま
	if _, _, err := s.CompleteRepoClone(ctx, "r1", "main", "s2", "/repos/app", 200); err == nil {
		t.Fatal("second completion must fail")
	}
	if _, _, err := s.CompleteRepoClone(ctx, "nope", "main", "s3", "/x", 200); !errors.Is(err, ErrNotFound) {
		t.Fatalf("err = %v", err)
	}
}

func TestMessageSeqAndPagination(t *testing.T) {
	s, _ := openTemp(t)
	seedRepo(t, s, "r1")
	must(s.CreateSession(ctx, "r1", "main", "s1", "/wt", 10))
	must(s.CreateSession(ctx, "r1", "dev", "s2", "/wt2", 10))
	for i := 1; i <= 7; i++ {
		m := must(s.AppendMessage(ctx, "s1", chat(protocol.HistRoleUser, "m", protocol.HistStatusComplete, int64(100+i))))
		if m.Seq != uint64(i) {
			t.Fatalf("seq = %d, want %d", m.Seq, i)
		}
	}
	if m := must(s.AppendMessage(ctx, "s2", chat(protocol.HistRoleUser, "x", protocol.HistStatusComplete, 50))); m.Seq != 1 {
		t.Fatalf("other session seq = %d", m.Seq)
	}
	sess := must(s.GetSession(ctx, "s1"))
	if sess.LastSeq != 7 || sess.LastActivityAt != 107 {
		t.Fatalf("session = %+v", sess)
	}
	if _, err := s.AppendMessage(ctx, "nope", chat(protocol.HistRoleUser, "m", protocol.HistStatusComplete, 1)); !errors.Is(err, ErrNotFound) {
		t.Fatalf("err = %v", err)
	}

	page := must(s.ListMessagesLatest(ctx, "s1", 3))
	if seqs(page) != "5,6,7" || !page.HasMore || *page.OldestSeq != 5 {
		t.Fatalf("latest = %s more=%v", seqs(page), page.HasMore)
	}
	page = must(s.ListMessagesBefore(ctx, "s1", 5, 3))
	if seqs(page) != "2,3,4" || !page.HasMore {
		t.Fatalf("before 5 = %s", seqs(page))
	}
	page = must(s.ListMessagesBefore(ctx, "s1", 2, 3))
	if seqs(page) != "1" || page.HasMore {
		t.Fatalf("before 2 = %s", seqs(page))
	}
	page = must(s.ListMessagesBefore(ctx, "s1", 0, 3))
	if len(page.Messages) != 0 || page.OldestSeq != nil || page.HasMore {
		t.Fatalf("before 0 = %+v", page)
	}
	page = must(s.ListMessagesLatest(ctx, "s1", 7))
	if seqs(page) != "1,2,3,4,5,6,7" || page.HasMore {
		t.Fatalf("all = %s more=%v", seqs(page), page.HasMore)
	}
	m := must(s.GetMessage(ctx, "s1", 3))
	if *m.Harness != protocol.HarnessKindPi || *m.Model != "m" || m.Effort != nil || m.ExitCode != nil {
		t.Fatalf("message = %+v", m)
	}
}

func seqs(p MessagePage) string {
	var b bytes.Buffer
	for i, m := range p.Messages {
		if i > 0 {
			b.WriteByte(',')
		}
		b.WriteString(itoa(m.Seq))
	}
	return b.String()
}

func itoa(n uint64) string {
	if n == 0 {
		return "0"
	}
	var d []byte
	for ; n > 0; n /= 10 {
		d = append([]byte{byte('0' + n%10)}, d...)
	}
	return string(d)
}

func TestParts(t *testing.T) {
	s, _ := openTemp(t)
	seedRepo(t, s, "r1")
	must(s.CreateSession(ctx, "r1", "main", "s1", "/wt", 10))
	m1 := must(s.AppendMessage(ctx, "s1", chat(protocol.HistRoleAssistant, "", protocol.HistStatusRunning, 20)))
	m2 := must(s.AppendMessage(ctx, "s1", chat(protocol.HistRoleAssistant, "", protocol.HistStatusRunning, 21)))

	text := protocol.Part{Kind: protocol.PartKindText, Text: "やあ"}
	tool := protocol.Part{Kind: protocol.PartKindTool, ToolID: "t1", Name: "read", Summary: "a.go", State: protocol.ToolStateRunning}
	edit := protocol.Part{Kind: protocol.PartKindFileEdit, Path: "a.go", Added: 3, Removed: 1}
	before := uint64(150000)
	compaction := protocol.Part{Kind: protocol.PartKindCompaction, Reason: protocol.CompactionOverflow, Summary: "要約", TokensBefore: &before}
	for i, p := range []protocol.Part{text, tool, edit, compaction} {
		if no := must(s.AppendPart(ctx, "s1", m1.Seq, p)); no != uint64(i) {
			t.Fatalf("part_no = %d, want %d", no, i)
		}
	}
	if no := must(s.AppendPart(ctx, "s1", m2.Seq, text)); no != 0 {
		t.Fatalf("other message part_no = %d", no)
	}
	tool.State = protocol.ToolStateDone
	if err := s.PutPart(ctx, "s1", m1.Seq, 1, tool); err != nil {
		t.Fatal(err)
	}
	got := must(s.ListParts(ctx, "s1", m1.Seq))
	want := []PartEntry{{0, text}, {1, tool}, {2, edit}, {3, compaction}}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("parts = %+v", got)
	}
	if _, err := s.AppendPart(ctx, "s1", 99, text); !errors.Is(err, ErrNotFound) {
		t.Fatalf("missing parent: err = %v", err)
	}
	if err := s.PutPart(ctx, "s1", 99, 0, text); !errors.Is(err, ErrNotFound) {
		t.Fatalf("missing parent: err = %v", err)
	}
	if _, err := s.AppendPart(ctx, "s1", m1.Seq, protocol.Part{}); !errors.Is(err, ErrInvalid) {
		t.Fatalf("unknown kind: err = %v", err)
	}
}

func TestPartMissingFieldsUseDefaults(t *testing.T) {
	s, _ := openTemp(t)
	seedRepo(t, s, "r1")
	must(s.CreateSession(ctx, "r1", "main", "s1", "/wt", 10))
	m := must(s.AppendMessage(ctx, "s1", chat(protocol.HistRoleAssistant, "", protocol.HistStatusComplete, 20)))
	for i, row := range [][2]string{{"tool", `{"toolId":"t"}`}, {"text", `{}`}, {"file_edit", `{"path":"a"}`}} {
		if _, err := s.w.ExecContext(ctx, `INSERT INTO parts VALUES (?, ?, ?, ?, ?)`, "s1", m.Seq, i, row[0], row[1]); err != nil {
			t.Fatal(err)
		}
	}
	got := must(s.ListParts(ctx, "s1", m.Seq))
	if got[0].Part.State != protocol.ToolStateDone || got[0].Part.ToolID != "t" {
		t.Fatalf("tool = %+v", got[0].Part)
	}
	if got[1].Part.Kind != protocol.PartKindText || got[2].Part.Path != "a" || got[2].Part.Added != 0 {
		t.Fatalf("parts = %+v", got)
	}
}

func TestOpenRecoversRunningMessages(t *testing.T) {
	s, path := openTemp(t)
	seedRepo(t, s, "r1")
	must(s.CreateSession(ctx, "r1", "main", "s1", "/wt", 10))
	must(s.AppendMessage(ctx, "s1", chat(protocol.HistRoleAssistant, "", protocol.HistStatusRunning, 20)))
	must(s.AppendMessage(ctx, "s1", shellMsg("sleep 9", protocol.HistStatusRunning, 21)))
	must(s.AppendMessage(ctx, "s1", chat(protocol.HistRoleUser, "hi", protocol.HistStatusComplete, 22)))
	s.Close()

	s2 := must(Open(ctx, path))
	defer s2.Close()
	page := must(s2.ListMessagesLatest(ctx, "s1", 10))
	want := []protocol.HistStatus{protocol.HistStatusInterrupted, protocol.HistStatusInterrupted, protocol.HistStatusComplete}
	for i, m := range page.Messages {
		if m.Status != want[i] {
			t.Fatalf("seq %d status = %s", m.Seq, m.Status)
		}
	}
	if n := must(s2.RecoverRunningMessages(ctx)); n != 0 {
		t.Fatalf("recovered again: %d", n)
	}
}

func TestUpdateMessageStatusKeepsShellMetadata(t *testing.T) {
	s, _ := openTemp(t)
	seedRepo(t, s, "r1")
	must(s.CreateSession(ctx, "r1", "main", "s1", "/wt", 10))
	m := must(s.AppendMessage(ctx, "s1", shellMsg("ls", protocol.HistStatusRunning, 20)))
	must(s.AppendShellOutput(ctx, "s1", m.Seq, []byte("out")))
	got := must(s.UpdateMessageStatus(ctx, "s1", m.Seq, protocol.HistStatusFailed, ptr(int64(2))))
	if got.Status != protocol.HistStatusFailed || *got.ExitCode != 2 || *got.OutputBytes != 3 || *got.OutputTruncated {
		t.Fatalf("message = %+v", got)
	}
	got = must(s.UpdateMessageStatus(ctx, "s1", m.Seq, protocol.HistStatusComplete, nil))
	if *got.ExitCode != 2 {
		t.Fatal("nil exit code must keep the old value")
	}
	if _, err := s.UpdateMessageStatus(ctx, "s1", 99, protocol.HistStatusComplete, nil); !errors.Is(err, ErrNotFound) {
		t.Fatalf("err = %v", err)
	}
}

func TestJournalRetentionMonotonicSeqAndResync(t *testing.T) {
	s, _ := openTemp(t)
	const base int64 = 1_700_000_000_000
	const day int64 = 24 * 60 * 60 * 1000
	j := func(typ string, at int64) JournalEntry {
		return must(s.AppendJournal(ctx, typ, jsontext.Value(`{"n":1}`), at))
	}
	e1, e2, e3 := j("repo.changed", base), j("chat.done", base+day), j("shell.exit", base+6*day)
	if e1.Seq != 1 || e2.Seq != 2 || e3.Seq != 3 {
		t.Fatalf("seqs = %d %d %d", e1.Seq, e2.Seq, e3.Seq)
	}
	if cur := must(s.CurrentJournalSeq(ctx)); cur != 3 {
		t.Fatalf("current = %d", cur)
	}
	// ちょうど 7 日では残り、7 日＋1ms で e1 だけ消える
	if n := must(s.PruneJournal(ctx, base+JournalRetentionMs)); n != 0 {
		t.Fatalf("pruned %d at exactly 7 days", n)
	}
	if n := must(s.PruneJournal(ctx, base+JournalRetentionMs+1)); n != 1 {
		t.Fatalf("pruned %d", n)
	}

	r := must(s.ResyncJournal(ctx, 3))
	if r.TooOld || len(r.Events) != 0 {
		t.Fatalf("resync 3 = %+v", r)
	}
	r = must(s.ResyncJournal(ctx, 1))
	if r.TooOld || !reflect.DeepEqual(r.Events, []JournalEntry{e2, e3}) {
		t.Fatalf("resync 1 = %+v", r)
	}
	for _, last := range []uint64{0, 99} {
		r = must(s.ResyncJournal(ctx, last))
		if !r.TooOld || r.CurrentSeq != 3 || *r.OldestAvailable != 2 {
			t.Fatalf("resync %d = %+v", last, r)
		}
	}

	if n := must(s.PruneJournal(ctx, base+6*day+JournalRetentionMs+1)); n != 2 {
		t.Fatalf("pruned %d", n)
	}
	if got := must(s.ListJournal(ctx)); len(got) != 0 {
		t.Fatalf("journal = %+v", got)
	}
	// 空になっても seq は戻らない
	if cur := must(s.CurrentJournalSeq(ctx)); cur != 3 {
		t.Fatalf("current after prune = %d", cur)
	}
	if r = must(s.ResyncJournal(ctx, 3)); r.TooOld {
		t.Fatalf("resync 3 after prune = %+v", r)
	}
	if r = must(s.ResyncJournal(ctx, 2)); !r.TooOld || r.OldestAvailable != nil {
		t.Fatalf("resync 2 after prune = %+v", r)
	}
	if e4 := j("file.changed", base+20*day); e4.Seq != 4 {
		t.Fatalf("seq after prune = %d", e4.Seq)
	}
}

func TestJournalPruneStopsAtFirstUnexpired(t *testing.T) {
	s, _ := openTemp(t)
	const now int64 = 10 * JournalRetentionMs
	// 時計が戻って、新しい seq に古い時刻が付いたもの
	for _, at := range []int64{1, now, 2, 3} {
		must(s.AppendJournal(ctx, "x", nil, at))
	}
	if n := must(s.PruneJournal(ctx, now)); n != 1 {
		t.Fatalf("pruned %d", n)
	}
	got := must(s.ListJournal(ctx))
	if len(got) != 3 || got[0].Seq != 2 {
		t.Fatalf("journal = %+v", got)
	}
	if string(got[0].Data) != "null" {
		t.Fatalf("nil data = %s", got[0].Data)
	}
	// 欠番を作ったら resync は TooOld
	if _, err := s.w.ExecContext(ctx, `DELETE FROM journal WHERE seq = 3`); err != nil {
		t.Fatal(err)
	}
	if r := must(s.ResyncJournal(ctx, 1)); !r.TooOld {
		t.Fatalf("gap not detected: %+v", r)
	}
}

func TestShellOutputPackingAndEviction(t *testing.T) {
	s, _ := openTemp(t)
	seedRepo(t, s, "r1")
	must(s.CreateSession(ctx, "r1", "main", "s1", "/wt", 10))

	m1 := must(s.AppendMessage(ctx, "s1", shellMsg("printf bin", protocol.HistStatusRunning, 20)))
	st := must(s.AppendShellOutput(ctx, "s1", m1.Seq, []byte("hello ")))
	if st.ChunkCount != 1 || st.TotalBytes != 6 || st.RetainedBytes != 6 || st.Truncated {
		t.Fatalf("stats = %+v", st)
	}
	st = must(s.AppendShellOutput(ctx, "s1", m1.Seq, []byte{0xff, 0x00, '!'}))
	if st.ChunkCount != 1 || st.TotalBytes != 9 {
		t.Fatalf("stats = %+v", st)
	}
	if got := must(s.ReadShellOutput(ctx, "s1", m1.Seq)); !bytes.Equal(got, []byte{'h', 'e', 'l', 'l', 'o', ' ', 0xff, 0x00, '!'}) {
		t.Fatalf("output = %q", got)
	}

	m2 := must(s.AppendMessage(ctx, "s1", shellMsg("yes", protocol.HistStatusRunning, 30)))
	for i := range ShellMaxChunks {
		st = must(s.AppendShellOutput(ctx, "s1", m2.Seq, bytes.Repeat([]byte{byte(i)}, ShellChunkSize)))
		if st.ChunkCount != i+1 || st.EvictedChunks != 0 || st.Truncated {
			t.Fatalf("chunk %d: stats = %+v", i, st)
		}
	}
	m := must(s.GetMessage(ctx, "s1", m2.Seq))
	if *m.OutputBytes != ShellMaxChunks*ShellChunkSize || *m.OutputTruncated {
		t.Fatalf("message at 160 = %+v", m)
	}
	for i := ShellMaxChunks; i < ShellMaxChunks+5; i++ {
		st = must(s.AppendShellOutput(ctx, "s1", m2.Seq, bytes.Repeat([]byte{byte(i)}, ShellChunkSize)))
		if st.ChunkCount != ShellMaxChunks || st.EvictedChunks != 1 || !st.Truncated || st.RetainedBytes != ShellMaxChunks*ShellChunkSize {
			t.Fatalf("chunk %d: stats = %+v", i, st)
		}
	}
	chunks := must(s.ListShellChunks(ctx, "s1", m2.Seq))
	if len(chunks) != ShellMaxChunks || chunks[0].ChunkNo != 5 || chunks[0].Data[0] != 5 || chunks[len(chunks)-1].ChunkNo != 164 {
		t.Fatalf("chunks: first=%d last=%d n=%d", chunks[0].ChunkNo, chunks[len(chunks)-1].ChunkNo, len(chunks))
	}

	page := func(off, max int) ([]byte, bool) {
		b, more, err := s.ReadShellOutputPage(ctx, "s1", m2.Seq, off, max)
		if err != nil {
			t.Fatal(err)
		}
		return b, more
	}
	if b, more := page(ShellChunkSize-1, 3); !bytes.Equal(b, []byte{5, 6, 6}) || !more {
		t.Fatalf("page across chunks = %v %v", b, more)
	}
	retained := ShellMaxChunks * ShellChunkSize
	if b, more := page(retained-2, 2); !bytes.Equal(b, []byte{164, 164}) || more {
		t.Fatalf("last page = %v %v", b, more)
	}
	if b, more := page(retained, 2); len(b) != 0 || more {
		t.Fatalf("past end = %v %v", b, more)
	}

	st = must(s.AppendShellOutput(ctx, "s1", m2.Seq, []byte("0123456789")))
	if st.ChunkCount != ShellMaxChunks || st.EvictedChunks != 1 || st.RetainedBytes != (ShellMaxChunks-1)*ShellChunkSize+10 ||
		st.TotalBytes != (ShellMaxChunks+5)*ShellChunkSize+10 {
		t.Fatalf("tail1 = %+v", st)
	}
	st = must(s.AppendShellOutput(ctx, "s1", m2.Seq, []byte("abcde")))
	if st.ChunkCount != ShellMaxChunks || st.EvictedChunks != 0 || !st.Truncated || st.TotalBytes != (ShellMaxChunks+5)*ShellChunkSize+15 {
		t.Fatalf("tail2 = %+v", st)
	}
	m = must(s.GetMessage(ctx, "s1", m2.Seq))
	if *m.OutputBytes != st.TotalBytes || !*m.OutputTruncated {
		t.Fatalf("final message = %+v", m)
	}
	if _, err := s.AppendShellOutput(ctx, "s1", 99, []byte("x")); !errors.Is(err, ErrNotFound) {
		t.Fatalf("missing parent: err = %v", err)
	}
}

func seedSessionData(t *testing.T, s *Store, sessionID string) {
	t.Helper()
	m1 := must(s.AppendMessage(ctx, sessionID, chat(protocol.HistRoleAssistant, "", protocol.HistStatusComplete, 100)))
	must(s.AppendPart(ctx, sessionID, m1.Seq, protocol.Part{Kind: protocol.PartKindText, Text: "x"}))
	m2 := must(s.AppendMessage(ctx, sessionID, shellMsg("ls", protocol.HistStatusComplete, 101)))
	must(s.AppendShellOutput(ctx, sessionID, m2.Seq, []byte("out")))
}

func countRows(t *testing.T, s *Store, table, sessionID string) int {
	t.Helper()
	var n int
	if err := s.w.QueryRowContext(ctx, `SELECT count(*) FROM `+table+` WHERE session_id = ?`, sessionID).Scan(&n); err != nil {
		t.Fatal(err)
	}
	return n
}

func assertSessionData(t *testing.T, s *Store, sessionID string, want int) {
	t.Helper()
	for table, per := range map[string]int{"messages": 2, "parts": 1, "shell_chunks": 1} {
		if n := countRows(t, s, table, sessionID); n != want*per {
			t.Fatalf("%s for %s = %d, want %d", table, sessionID, n, want*per)
		}
	}
}

func TestDeleteSessionCascadesOnlyItsData(t *testing.T) {
	s, _ := openTemp(t)
	seedRepo(t, s, "r1")
	seedRepo(t, s, "r2")
	must(s.CreateSession(ctx, "r1", "feat", "s1", "/a", 1))
	must(s.CreateSession(ctx, "r1", "feat/x", "s2", "/b", 1))
	must(s.CreateSession(ctx, "r2", "feat", "s3", "/c", 1))
	for _, id := range []string{"s1", "s2", "s3"} {
		seedSessionData(t, s, id)
	}
	if !must(s.DeleteSession(ctx, "s1")) {
		t.Fatal("delete returned false")
	}
	if must(s.DeleteSession(ctx, "s1")) {
		t.Fatal("second delete returned true")
	}
	assertSessionData(t, s, "s1", 0)
	assertSessionData(t, s, "s2", 1)
	assertSessionData(t, s, "s3", 1)
}

func TestDeleteRepoCascadesOnlyItsData(t *testing.T) {
	s, _ := openTemp(t)
	seedRepo(t, s, "r1")
	seedRepo(t, s, "r2")
	must(s.CreateSession(ctx, "r1", "main", "s1", "/a", 1))
	must(s.CreateSession(ctx, "r1", "dev", "s2", "/b", 1))
	must(s.CreateSession(ctx, "r2", "main", "s3", "/c", 1))
	for _, id := range []string{"s1", "s2", "s3"} {
		seedSessionData(t, s, id)
	}
	must(s.AppendJournal(ctx, "repo.changed", nil, 1))
	if err := s.SaveHostConfig(ctx, HostConfig{ReposRoot: ptr("/repos")}); err != nil {
		t.Fatal(err)
	}
	if !must(s.DeleteRepo(ctx, "r1")) {
		t.Fatal("delete returned false")
	}
	if _, err := s.GetRepo(ctx, "r1"); !errors.Is(err, ErrNotFound) {
		t.Fatalf("err = %v", err)
	}
	if got := must(s.ListSessions(ctx, "r1")); len(got) != 0 {
		t.Fatalf("sessions left: %+v", got)
	}
	assertSessionData(t, s, "s1", 0)
	assertSessionData(t, s, "s2", 0)
	assertSessionData(t, s, "s3", 1)
	if len(must(s.ListJournal(ctx))) != 1 || *must(s.LoadHostConfig(ctx)).ReposRoot != "/repos" {
		t.Fatal("journal or config was touched")
	}
}

func TestRewindDeletesFromSeqAndClearsHarnessSessions(t *testing.T) {
	s, _ := openTemp(t)
	seedRepo(t, s, "r1")
	must(s.CreateSession(ctx, "r1", "main", "s1", "/wt", 10))
	must(s.CreateSession(ctx, "r1", "dev", "s2", "/wt2", 10))
	seedSessionData(t, s, "s1") // seq 1（パート）, 2（シェル出力）
	seedSessionData(t, s, "s2")
	u3 := must(s.AppendMessage(ctx, "s1", chat(protocol.HistRoleUser, "q", protocol.HistStatusComplete, 102)))
	a4 := must(s.AppendMessage(ctx, "s1", chat(protocol.HistRoleAssistant, "", protocol.HistStatusComplete, 103)))
	must(s.AppendPart(ctx, "s1", a4.Seq, protocol.Part{Kind: protocol.PartKindText, Text: "a"}))
	if !must(s.SetHarnessSessionIfGeneration(ctx, "s1", protocol.HarnessKindPi, "pi-1", 0)) {
		t.Fatal("harness session not saved")
	}

	res := must(s.RewindAndAppendChat(ctx, "s1", u3.Seq,
		chat(protocol.HistRoleUser, "q2", protocol.HistStatusComplete, 200),
		chat(protocol.HistRoleAssistant, "", protocol.HistStatusRunning, 201)))
	if res.User.Seq != 5 || res.Assistant.Seq != 6 || res.RewindGeneration != 1 {
		t.Fatalf("rewind = %+v", res)
	}
	page := must(s.ListMessagesLatest(ctx, "s1", 10))
	if seqs(page) != "1,2,5,6" {
		t.Fatalf("seqs after rewind = %s", seqs(page))
	}
	if n := countRows(t, s, "parts", "s1"); n != 1 {
		t.Fatalf("parts left = %d", n)
	}
	sess := must(s.GetSession(ctx, "s1"))
	if len(sess.HarnessSessions) != 0 || sess.LastSeq != 6 || sess.LastActivityAt != 201 {
		t.Fatalf("session = %+v", sess)
	}
	// 旧世代の実行は会話 ID を書き戻せない
	if must(s.SetHarnessSessionIfGeneration(ctx, "s1", protocol.HarnessKindPi, "pi-old", 0)) {
		t.Fatal("old generation wrote back")
	}
	if !must(s.SetHarnessSessionIfGeneration(ctx, "s1", otherHarness, "cc-1", 1)) {
		t.Fatal("current generation not saved")
	}
	if hs := must(s.GetSession(ctx, "s1")).HarnessSessions; !reflect.DeepEqual(hs, map[protocol.HarnessKind]string{otherHarness: "cc-1"}) {
		t.Fatalf("harness sessions = %v", hs)
	}
	assertSessionData(t, s, "s2", 1)

	if _, err := s.RewindAndAppendChat(ctx, "s1", 3, NewMessage{}, NewMessage{}); !errors.Is(err, ErrNotFound) {
		t.Fatalf("deleted seq: err = %v", err)
	}
	if _, err := s.RewindAndAppendChat(ctx, "s1", 0, NewMessage{}, NewMessage{}); !errors.Is(err, ErrInvalid) {
		t.Fatalf("seq 0: err = %v", err)
	}
	if _, err := s.SetHarnessSessionIfGeneration(ctx, "nope", protocol.HarnessKindPi, "x", 0); !errors.Is(err, ErrNotFound) {
		t.Fatalf("err = %v", err)
	}
}

func TestConfigRoundtripAndUnknownNamesIgnored(t *testing.T) {
	s, _ := openTemp(t)
	cfg := must(s.LoadHostConfig(ctx))
	if cfg.ReposRoot != nil || cfg.DefaultHarness != protocol.HarnessKindPi || cfg.InstallDone {
		t.Fatalf("default = %+v", cfg)
	}
	if _, err := s.w.ExecContext(ctx, `INSERT INTO config VALUES ('future_option', '{"x":1}')`); err != nil {
		t.Fatal(err)
	}
	want := HostConfig{ReposRoot: ptr("/home/u/remoru/repos"), DefaultHarness: otherHarness, InstallDone: true}
	if err := s.SaveHostConfig(ctx, want); err != nil {
		t.Fatal(err)
	}
	if got := must(s.LoadHostConfig(ctx)); !reflect.DeepEqual(got, want) {
		t.Fatalf("got %+v", got)
	}
	if err := s.SaveHostConfig(ctx, HostConfig{}); err != nil {
		t.Fatal(err)
	}
	if got := must(s.LoadHostConfig(ctx)); got.ReposRoot != nil || got.DefaultHarness != protocol.HarnessKindPi {
		t.Fatalf("after clear = %+v", got)
	}
}

func TestConcurrentWritesHaveNoSeqGaps(t *testing.T) {
	s, _ := openTemp(t)
	seedRepo(t, s, "r1")
	must(s.CreateSession(ctx, "r1", "main", "s1", "/wt", 10))
	const workers, each = 8, 25
	var wg sync.WaitGroup
	errs := make(chan error, workers*each)
	for range workers {
		wg.Go(func() {
			for range each {
				if _, err := s.AppendMessage(ctx, "s1", chat(protocol.HistRoleUser, "m", protocol.HistStatusComplete, 1)); err != nil {
					errs <- err
				}
				if _, err := s.AppendJournal(ctx, "x", nil, 1); err != nil {
					errs <- err
				}
			}
		})
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		t.Fatal(err)
	}
	page := must(s.ListMessagesLatest(ctx, "s1", workers*each))
	for i, m := range page.Messages {
		if m.Seq != uint64(i+1) {
			t.Fatalf("seq %d at %d", m.Seq, i)
		}
	}
	if len(page.Messages) != workers*each || must(s.CurrentJournalSeq(ctx)) != workers*each {
		t.Fatalf("messages = %d", len(page.Messages))
	}
}

func TestReadsDoNotWaitForWriteTransaction(t *testing.T) {
	s, _ := openTemp(t)
	seedRepo(t, s, "r1")
	// 書き込みのトランザクションを開いたまま、読み取りが前の確定した内容を返す（WAL）
	err := s.writeTx(ctx, func(tx *sql.Tx) error {
		if _, err := tx.ExecContext(ctx, `UPDATE repos SET name = 'changed' WHERE id = 'r1'`); err != nil {
			return err
		}
		r, err := s.GetRepo(ctx, "r1")
		if err != nil {
			return err
		}
		if r.Name != "r1" {
			t.Errorf("read saw uncommitted name %q", r.Name)
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	if r := must(s.GetRepo(ctx, "r1")); r.Name != "changed" {
		t.Fatalf("name = %q", r.Name)
	}
}

func TestBrokenHarnessSessionsReadAsEmpty(t *testing.T) {
	s, _ := openTemp(t)
	seedRepo(t, s, "r1")
	must(s.CreateSession(ctx, "r1", "main", "s1", "/wt", 10))
	if _, err := s.w.ExecContext(ctx, `UPDATE sessions SET harness_sessions = 'not json' WHERE id = 's1'`); err != nil {
		t.Fatal(err)
	}
	if sess := must(s.GetSession(ctx, "s1")); len(sess.HarnessSessions) != 0 {
		t.Fatalf("harness sessions = %v", sess.HarnessSessions)
	}
}
