package shell

import (
	"context"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/itiwoja/remoru/internal/dispatch"
	"github.com/itiwoja/remoru/internal/dispatch/dispatchtest"
	"github.com/itiwoja/remoru/internal/filesvc"
	"github.com/itiwoja/remoru/internal/protocol"
	"github.com/itiwoja/remoru/internal/store"
)

type fixture struct {
	t   *testing.T
	r   *Runner
	dc  *dispatch.Context
	rec *dispatchtest.Recorder
	wt  string
	sid string
}

func newFixture(t *testing.T) *fixture {
	abortKillGrace, pipeDrainTimeout = 500*time.Millisecond, 300*time.Millisecond
	dc, rec := dispatchtest.Setup(t)
	ctx := context.Background()
	wt := t.TempDir()
	dc.Store.PutRepo(ctx, store.Repo{ID: "01R", Name: "r", Path: wt, CloneState: protocol.RepoStatusReady, DefaultHarness: protocol.HarnessKindPi})
	dc.Store.CreateSession(ctx, "01R", "main", "01S", wt, 0)
	r := New(dc)
	f := &fixture{t: t, r: r, dc: dc, rec: rec, wt: wt, sid: "01S"}
	t.Cleanup(func() { r.AbortSessionsAndWait([]string{"01S"}, 5*time.Second) })
	return f
}

func (f *fixture) do(typ string, data any) protocol.Envelope {
	f.t.Helper()
	req := dispatchtest.Req(typ, data)
	f.r.Handle(context.Background(), req)
	r, ok := f.rec.Reply(req.ID)
	if !ok {
		f.t.Fatalf("no reply to %s", typ)
	}
	return r
}

// exec はコマンドを動かして runId を返す。
func (f *fixture) exec(cmd string) string {
	f.t.Helper()
	r := f.do("shell.exec", protocol.ShellExec{SessionID: f.sid, Command: cmd})
	if r.Error != nil {
		f.t.Fatalf("exec: %+v", r.Error)
	}
	return dispatchtest.Decode[protocol.ShellExecResponse](f.t, r).RunID
}

// exit は runId の shell.exit を待つ。
func (f *fixture) exit(runID string, wait time.Duration) protocol.ShellExit {
	f.t.Helper()
	var out protocol.ShellExit
	f.rec.WaitFor(f.t, wait, func(envs []protocol.Envelope) bool {
		for _, e := range envs {
			if e.Type == "shell.exit" {
				x := dispatchtest.Decode[protocol.ShellExit](f.t, e)
				if x.RunID == runID {
					out = x
					return true
				}
			}
		}
		return false
	})
	return out
}

func (f *fixture) output(runID string) string {
	var b strings.Builder
	for _, e := range f.rec.OfType("shell.chunk") {
		c := dispatchtest.Decode[protocol.ShellChunk](f.t, e)
		if c.RunID == runID {
			b.WriteString(c.Data)
		}
	}
	return b.String()
}

func TestExecRunsInWorktreeAndStreams(t *testing.T) {
	f := newFixture(t)
	run := f.exec("pwd; echo out; echo err 1>&2; printf 'あい'")
	x := f.exit(run, 5*time.Second)
	if x.Status != protocol.ShellExitStatusExited || x.ExitCode == nil || *x.ExitCode != 0 || x.Truncated {
		t.Fatalf("exit = %+v", x)
	}
	out := f.output(run)
	real, _ := filepath.EvalSymlinks(f.wt)
	for _, want := range []string{real, "out\n", "err\n", "あい"} {
		if !strings.Contains(out, want) {
			t.Errorf("output %q lacks %q", out, want)
		}
	}
	msg, err := f.dc.Store.GetMessage(context.Background(), f.sid, 1)
	if err != nil || msg.Kind != protocol.HistKindShell || msg.Status != protocol.HistStatusComplete || *msg.ExitCode != 0 || msg.Content != "pwd; echo out; echo err 1>&2; printf 'あい'" {
		t.Fatalf("msg = %+v %v", msg, err)
	}
	saved, _ := f.dc.Store.ReadShellOutput(context.Background(), f.sid, 1)
	if !strings.Contains(string(saved), "out\n") || *msg.OutputBytes != uint64(len(saved)) {
		t.Fatalf("saved = %q bytes=%d", saved, *msg.OutputBytes)
	}
	if len(f.r.ActiveRuns()) != 0 {
		t.Fatal("run should be removed")
	}
	if !f.rec.Finished(run) {
		t.Fatal("chunk buffer should be released")
	}
	// shell.exit は ★ イベント
	if e := f.rec.OfType("shell.exit")[0]; e.Seq == nil {
		t.Fatal("shell.exit must be journaled")
	}
}

func TestNonzeroExitCode(t *testing.T) {
	f := newFixture(t)
	x := f.exit(f.exec("exit 7"), 5*time.Second)
	if *x.ExitCode != 7 {
		t.Fatal(*x.ExitCode)
	}
	x = f.exit(f.exec("kill -TERM $$"), 5*time.Second)
	if *x.ExitCode != 128+15 {
		t.Fatal(*x.ExitCode)
	}
}

func TestExecValidation(t *testing.T) {
	f := newFixture(t)
	if r := f.do("shell.exec", protocol.ShellExec{SessionID: f.sid, Command: "  "}); r.Error == nil || r.Error.Code != protocol.ErrorCodeInvalidParam {
		t.Fatal(r.Error)
	}
	if r := f.do("shell.exec", protocol.ShellExec{SessionID: "nope", Command: "true"}); r.Error == nil || r.Error.Code != protocol.ErrorCodeNotFound {
		t.Fatal(r.Error)
	}
	os.RemoveAll(f.wt)
	if r := f.do("shell.exec", protocol.ShellExec{SessionID: f.sid, Command: "true"}); r.Error == nil || r.Error.Code != protocol.ErrorCodeNotFound {
		t.Fatal(r.Error)
	}
}

func TestExecRefusedWhileExclusive(t *testing.T) {
	f := newFixture(t)
	release := f.dc.Gate.Exclusive(f.sid, time.Second)
	defer release()
	if r := f.do("shell.exec", protocol.ShellExec{SessionID: f.sid, Command: "true"}); r.Error == nil || r.Error.Code != protocol.ErrorCodeInternal {
		t.Fatal(r.Error)
	}
}

func waitPidFile(t *testing.T, path string) int {
	t.Helper()
	for range 200 {
		if b, err := os.ReadFile(path); err == nil {
			if pid, err := strconv.Atoi(strings.TrimSpace(string(b))); err == nil && pid > 0 {
				return pid
			}
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatal("pid file not written")
	return 0
}

func waitGone(t *testing.T, pid int, wait time.Duration) {
	t.Helper()
	deadline := time.Now().Add(wait)
	for time.Now().Before(deadline) {
		if syscall.Kill(pid, 0) != nil {
			return
		}
		// ゾンビは消えたとみなす
		if b, err := os.ReadFile("/proc/" + strconv.Itoa(pid) + "/stat"); err == nil && strings.Contains(string(b), ") Z") {
			return
		}
		time.Sleep(20 * time.Millisecond)
	}
	t.Fatalf("pid %d still alive", pid)
}

func TestAbortSendsSIGINT(t *testing.T) {
	f := newFixture(t)
	run := f.exec("trap 'echo got-int; exit 3' INT; while :; do sleep 0.05; done")
	time.Sleep(200 * time.Millisecond)
	if r := f.do("shell.abort", protocol.ShellAbort{RunID: run}); r.Error != nil {
		t.Fatal(r.Error)
	}
	x := f.exit(run, 5*time.Second)
	if x.Status != protocol.ShellExitStatusAborted || x.ExitCode != nil {
		t.Fatalf("exit = %+v", x)
	}
	msg, _ := f.dc.Store.GetMessage(context.Background(), f.sid, 1)
	if msg.Status != protocol.HistStatusInterrupted {
		t.Fatal(msg.Status)
	}
	// 終わった・知らない runId でも成功
	if r := f.do("shell.abort", protocol.ShellAbort{RunID: run}); r.Error != nil {
		t.Fatal(r.Error)
	}
	if r := f.do("shell.abort", protocol.ShellAbort{RunID: "unknown"}); r.Error != nil {
		t.Fatal(r.Error)
	}
}

func TestAbortEscalatesToSIGKILL(t *testing.T) {
	f := newFixture(t)
	pidFile := filepath.Join(t.TempDir(), "pid")
	run := f.exec("trap '' INT; echo $$ > " + pidFile + "; while :; do sleep 0.05; done")
	pid := waitPidFile(t, pidFile)
	f.do("shell.abort", protocol.ShellAbort{RunID: run})
	x := f.exit(run, 5*time.Second)
	if x.Status != protocol.ShellExitStatusAborted {
		t.Fatal(x.Status)
	}
	waitGone(t, pid, 3*time.Second)
}

func TestAbortKillsBackgroundChildIgnoringSIGINT(t *testing.T) {
	f := newFixture(t)
	pidFile := filepath.Join(t.TempDir(), "pid")
	run := f.exec("sh -c 'trap \"\" INT; echo $$ > " + pidFile + "; exec sleep 30' & wait")
	pid := waitPidFile(t, pidFile)
	f.do("shell.abort", protocol.ShellAbort{RunID: run})
	f.exit(run, 5*time.Second)
	waitGone(t, pid, 3*time.Second)
}

func TestExitEvenIfBackgroundChildHoldsPipes(t *testing.T) {
	f := newFixture(t)
	pidFile := filepath.Join(t.TempDir(), "pid")
	start := time.Now()
	run := f.exec("sleep 30 & echo $! > " + pidFile + "; echo started")
	x := f.exit(run, 5*time.Second)
	if x.Status != protocol.ShellExitStatusExited || *x.ExitCode != 0 {
		t.Fatalf("exit = %+v", x)
	}
	if time.Since(start) > 3*time.Second {
		t.Fatal("exit waited for the background child")
	}
	if !strings.Contains(f.output(run), "started") {
		t.Fatal("output lost")
	}
	syscall.Kill(waitPidFile(t, pidFile), syscall.SIGKILL)
}

func TestAbortAfterMainExitedStillReachesDescendants(t *testing.T) {
	f := newFixture(t)
	pidFile := filepath.Join(t.TempDir(), "pid")
	pipeDrainTimeout = 2 * time.Second
	run := f.exec("sleep 30 & echo $! > " + pidFile)
	pid := waitPidFile(t, pidFile)
	time.Sleep(100 * time.Millisecond) // 本体は終わり、子がパイプを持っている
	f.do("shell.abort", protocol.ShellAbort{RunID: run})
	f.exit(run, 5*time.Second)
	waitGone(t, pid, 3*time.Second)
}

func TestAbortSessionsAndWait(t *testing.T) {
	f := newFixture(t)
	run := f.exec("while :; do sleep 0.05; done")
	if len(f.r.ActiveRuns()) != 1 {
		t.Fatal("should be active")
	}
	if !f.dc.AbortRunsAndWait([]string{f.sid}, 5*time.Second) {
		t.Fatal("abort did not finish")
	}
	// 待ち終えた時点で shell.exit は記録済み
	if len(f.rec.OfType("shell.exit")) != 1 || len(f.r.ActiveRuns()) != 0 {
		t.Fatal("shell.exit must be recorded before AbortRunsAndWait returns")
	}
	_ = run
	if !f.r.AbortSessionsAndWait([]string{"other"}, time.Second) {
		t.Fatal("nothing to abort is ok")
	}
}

func TestOutputOver10MBTruncatesAndKeepsTotal(t *testing.T) {
	f := newFixture(t)
	// 11 MiB を出す
	run := f.exec("head -c 11534336 /dev/zero | tr '\\0' 'a'")
	x := f.exit(run, 30*time.Second)
	if !x.Truncated {
		t.Fatal("should be truncated")
	}
	msg, _ := f.dc.Store.GetMessage(context.Background(), f.sid, 1)
	if *msg.OutputBytes != 11534336 || !*msg.OutputTruncated {
		t.Fatalf("bytes=%d trunc=%v", *msg.OutputBytes, *msg.OutputTruncated)
	}
	saved, _ := f.dc.Store.ReadShellOutput(context.Background(), f.sid, 1)
	if len(saved) > store.ShellChunkSize*store.ShellMaxChunks {
		t.Fatal(len(saved))
	}
}

func TestTruncatedCombinesGatewayFlag(t *testing.T) {
	f := newFixture(t)
	f.r.beforeRegister = nil
	run := f.exec("sleep 0.2; echo x")
	f.rec.SetTruncated(run)
	if x := f.exit(run, 5*time.Second); !x.Truncated {
		t.Fatal("gateway truncation must be reflected")
	}
}

func TestOutputPages(t *testing.T) {
	f := newFixture(t)
	ctx := context.Background()
	// 1 ページ（256 KiB）を超える、境界に多バイト文字が来る出力
	run := f.exec("i=0; while [ $i -lt 100000 ]; do printf 'あ'; i=$((i+1)); done")
	f.exit(run, 30*time.Second)
	var all strings.Builder
	var offset uint64
	pages := 0
	for {
		r := f.do("shell.output", protocol.ShellOutput{SessionID: f.sid, Seq: 1, Offset: offset})
		if r.Error != nil {
			t.Fatal(r.Error)
		}
		page := dispatchtest.Decode[protocol.ShellOutputResponse](t, r)
		all.WriteString(page.Data)
		pages++
		if page.NextOffset == nil {
			break
		}
		offset = *page.NextOffset
	}
	if pages < 2 || all.String() != strings.Repeat("あ", 100000) {
		t.Fatalf("pages=%d len=%d", pages, len(all.String()))
	}
	// 実行中・チャット・知らない seq
	f.dc.Store.AppendMessage(ctx, f.sid, store.NewMessage{Role: protocol.HistRoleUser, Kind: protocol.HistKindShell, Content: "x", Status: protocol.HistStatusRunning})
	if r := f.do("shell.output", protocol.ShellOutput{SessionID: f.sid, Seq: 2}); r.Error == nil || r.Error.Code != protocol.ErrorCodeInvalidParam {
		t.Fatal(r.Error)
	}
	f.dc.Store.AppendMessage(ctx, f.sid, store.NewMessage{Role: protocol.HistRoleUser, Kind: protocol.HistKindChat, Content: "x", Status: protocol.HistStatusComplete})
	for _, seq := range []uint64{3, 99} {
		if r := f.do("shell.output", protocol.ShellOutput{SessionID: f.sid, Seq: seq}); r.Error == nil || r.Error.Code != protocol.ErrorCodeNotFound {
			t.Fatal(seq, r.Error)
		}
	}
	if r := f.do("shell.output", protocol.ShellOutput{SessionID: "other", Seq: 1}); r.Error == nil || r.Error.Code != protocol.ErrorCodeNotFound {
		t.Fatal(r.Error)
	}
}

func TestUTF8Decoder(t *testing.T) {
	var d utf8Decoder
	b := []byte("aあい")
	got := d.push(b[:2]) + d.push(b[2:5]) + d.push(b[5:]) + d.finish()
	if got != "aあい" {
		t.Fatal(got)
	}
	if got := d.push([]byte{'x', 0xff, 'y'}); got != "x�y" {
		t.Fatalf("%q", got)
	}
	if got := d.push([]byte{0xe3, 0x81}) + d.finish(); got != "�" {
		t.Fatalf("%q", got)
	}
	if got := trimIncompleteTail([]byte("aあ")[:3]); string(got) != "a" {
		t.Fatalf("%q", got)
	}
	if got := trimIncompleteTail([]byte("aあ")); string(got) != "aあ" {
		t.Fatalf("%q", got)
	}
}

func TestFileChangesAreSentOnceAfterExit(t *testing.T) {
	f := newFixture(t)
	f.dc.Watcher = filesvc.NewWatcher()
	run := f.exec("echo a > a.txt; echo b > b.txt")
	f.exit(run, 5*time.Second)
	envs := f.rec.WaitFor(t, 5*time.Second, func(e []protocol.Envelope) bool {
		return len(f.rec.OfType("file.changed")) == 1
	})
	// file.changed は shell.exit のあと
	var order []string
	for _, e := range envs {
		if e.Type == "shell.exit" || e.Type == "file.changed" {
			order = append(order, e.Type)
		}
	}
	if strings.Join(order, ",") != "shell.exit,file.changed" {
		t.Fatal(order)
	}
	c := dispatchtest.Decode[protocol.FileChanged](t, f.rec.OfType("file.changed")[0])
	if len(c.Changes) != 2 || c.Changes[0].Path != "a.txt" || c.Changes[1].Path != "b.txt" {
		t.Fatal(c.Changes)
	}
	// 何も変えない実行では送らない
	f.exit(f.exec("true"), 5*time.Second)
	if len(f.rec.OfType("file.changed")) != 1 {
		t.Fatal("no file.changed expected")
	}
}
