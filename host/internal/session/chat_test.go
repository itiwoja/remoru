package session

import (
	"context"
	"encoding/base64"
	"github.com/itiwoja/remoru/host/internal/attach"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/itiwoja/remoru/host/internal/dispatch/dispatchtest"
	"github.com/itiwoja/remoru/host/internal/filesvc"
	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

const (
	pi = protocol.HarnessKindPi
	// other は 2 つ目のハーネス（テストの中だけ）。セッションがハーネスごとに会話 ID を分けて持つことを確かめる
	other = protocol.HarnessKind("other")
)

func TestChatNewClearsHistoryAndResumeRestoresLatestHarnessSession(t *testing.T) {
	h := newFake(pi)
	h.push(plan{steps: []step{{sid: "old-session"}, {done: ptr(harness.Completed(nil))}}})
	f := newFixture(t, h)
	run := f.send(pi, "hello")
	f.finished(run.RunID)
	if f.messageCount() != 2 {
		t.Fatalf("messages = %d", f.messageCount())
	}

	if r := f.do("chat.new", protocol.ChatNew{SessionID: f.sid}); r.Error != nil {
		t.Fatal(r.Error)
	}
	if f.messageCount() != 0 {
		t.Fatalf("messages after chat.new = %d", f.messageCount())
	}
	sess, err := f.dc.Store.GetSession(context.Background(), f.sid)
	if err != nil || len(sess.HarnessSessions) != 0 || sess.RewindGeneration != 1 {
		t.Fatalf("session after chat.new = %+v, err = %v", sess, err)
	}

	if r := f.do("chat.resume", protocol.ChatResume{SessionID: f.sid, Harness: pi}); r.Error != nil {
		t.Fatal(r.Error)
	}
	sess, err = f.dc.Store.GetSession(context.Background(), f.sid)
	if err != nil || sess.HarnessSessions[pi] != "resumed-session" {
		t.Fatalf("session after chat.resume = %+v, err = %v", sess, err)
	}
}

func TestChatStreamsPartsUpsertsToolsAndSavesSessionID(t *testing.T) {
	h := newFake(pi)
	usage := &protocol.Usage{Input: 10, Output: 20}
	h.push(plan{steps: []step{
		{sid: "pi-sess-1"},
		text("こんに"),
		text("ちは"),
		tool("t1", "bash", "ls", protocol.ToolStateRunning),
		text("見ます"),
		tool("t1", "bash", "ls -la", protocol.ToolStateDone),
		fileEdit("a.go", 3, 1),
		done(harness.Completed(usage)),
	}})
	f := newFixture(t, h)
	effort := "high"
	p := f.sendReq(pi, "やって")
	p.Effort = &effort
	res := f.sendWith(p)
	if !res.HarnessContextFresh {
		t.Fatal("first run should be fresh")
	}
	d, env := f.done(res.RunID)
	if env.Seq == nil || d.Status != protocol.ChatStatusCompleted || d.Error != nil || !reflect.DeepEqual(d.Usage, usage) || d.Truncated {
		t.Fatalf("%+v seq=%v", d, env.Seq)
	}
	f.finished(res.RunID)

	// chunk は届いた順にそのまま送る（tool の上書きもそのまま）
	if got := f.chunks(res.RunID); len(got) != 6 || got[0].Text != "こんに" || got[4].Summary != "ls -la" || got[5].Kind != protocol.PartKindFileEdit {
		t.Fatalf("%+v", got)
	}
	// chunk は chat.done より前
	var order []string
	for _, e := range f.rec.Sent() {
		if e.Type == "chat.chunk" || e.Type == "chat.done" {
			order = append(order, e.Type)
		}
	}
	if order[len(order)-1] != "chat.done" {
		t.Fatal(order)
	}

	hist := f.histLoad()
	if len(hist.Messages) != 2 {
		t.Fatalf("%+v", hist.Messages)
	}
	a, u := hist.Messages[0], hist.Messages[1]
	if u.Role != protocol.HistRoleUser || u.Content != "やって" || u.Status != protocol.HistStatusComplete || u.Parts != nil || *u.Effort != "high" || *u.Model != "gpt-5" {
		t.Fatalf("user %+v", u)
	}
	want := protocol.PartList{
		{Kind: protocol.PartKindText, Text: "こんにちは"},
		{Kind: protocol.PartKindTool, ToolID: "t1", Name: "bash", Summary: "ls -la", State: protocol.ToolStateDone},
		{Kind: protocol.PartKindText, Text: "見ます"},
		{Kind: protocol.PartKindFileEdit, Path: "a.go", Added: 3, Removed: 1},
	}
	if a.Role != protocol.HistRoleAssistant || a.Status != protocol.HistStatusComplete || *a.Harness != pi || !reflect.DeepEqual(a.Parts, want) {
		t.Fatalf("assistant %+v", a)
	}
	sess, err := f.dc.Store.GetSession(context.Background(), f.sid)
	if err != nil || sess.HarnessSessions[pi] != "pi-sess-1" {
		t.Fatal(sess.HarnessSessions, err)
	}
	if r := h.requests()[0]; r.Cwd != f.wt || r.Model != "gpt-5" || r.Effort != "high" || r.Text != "やって" || r.SessionID != "" {
		t.Fatalf("%+v", r)
	}
}

func TestChatSendAppendsRunningAssistantBeforeReplying(t *testing.T) {
	h := newFake(pi)
	release := make(chan struct{})
	h.push(plan{steps: []step{{wait: release}}})
	f := newFixture(t, h)
	res := f.send(pi, "hi")
	// 応答の時点で user と running の assistant が履歴にある
	hist := f.histLoad()
	if len(hist.Messages) != 2 || hist.Messages[0].Status != protocol.HistStatusRunning || hist.Messages[0].Parts == nil {
		t.Fatalf("%+v", hist.Messages)
	}
	runs := f.chat.ActiveRuns()
	if len(runs) != 1 || runs[0].RunID != res.RunID || runs[0].SessionID != f.sid || runs[0].Kind != protocol.RunKindChat {
		t.Fatalf("%+v", runs)
	}
	close(release)
	f.finished(res.RunID)
	if len(f.chat.ActiveRuns()) != 0 {
		t.Fatal("run should be removed")
	}
}

func TestChatTextIsSavedEvery500msDuringRun(t *testing.T) {
	h := newFake(pi)
	release := make(chan struct{})
	h.push(plan{steps: []step{text("a"), text("b"), text("c"), {wait: release}, text("d"), done(harness.Completed(nil))}})
	f := newFixture(t, h)
	res := f.send(pi, "hi")
	ctx := context.Background()
	// 500ms 以内に 1 つのパートにまとめて保存する
	time.Sleep(100 * time.Millisecond)
	if parts, _ := f.dc.Store.ListParts(ctx, f.sid, 2); len(parts) != 0 {
		t.Fatalf("saved too early: %+v", parts)
	}
	waitFor(t, func() bool {
		parts, _ := f.dc.Store.ListParts(ctx, f.sid, 2)
		return len(parts) == 1 && parts[0].Part.Text == "abc"
	})
	close(release)
	f.finished(res.RunID)
	// 残りは終わったときに保存する
	parts, _ := f.dc.Store.ListParts(ctx, f.sid, 2)
	if len(parts) != 2 || parts[1].Part.Text != "d" {
		t.Fatalf("%+v", parts)
	}
}

func TestChatAbortKeepsPartialPartsAndAcceptsUnknownRun(t *testing.T) {
	h := newFake(pi)
	h.push(plan{steps: []step{text("途中まで"), {wait: make(chan struct{})}}})
	f := newFixture(t, h)
	res := f.send(pi, "hi")
	waitFor(t, func() bool { return len(f.chunks(res.RunID)) == 1 })
	if r := f.do("chat.abort", protocol.ChatAbort{RunID: res.RunID}); r.Error != nil {
		t.Fatal(r.Error)
	}
	d, _ := f.done(res.RunID)
	if d.Status != protocol.ChatStatusAborted || h.abortCount() != 1 {
		t.Fatalf("%+v aborts=%d", d, h.abortCount())
	}
	f.finished(res.RunID)
	a := f.histLoad().Messages[0]
	if a.Status != protocol.HistStatusInterrupted || len(a.Parts) != 1 || a.Parts[0].Text != "途中まで" {
		t.Fatalf("%+v", a)
	}
	// 終わった実行・知らない実行でも成功
	for _, id := range []string{res.RunID, "01UNKNOWN"} {
		if r := f.do("chat.abort", protocol.ChatAbort{RunID: id}); r.Error != nil {
			t.Fatal(r.Error)
		}
	}
}

// Start が返る前に届いた中断も、返ったあとに伝える。
func TestChatAbortBeforeStartReturnsIsApplied(t *testing.T) {
	h := &slowStart{fakeHarness: newFake(pi), gate: make(chan struct{})}
	h.push(plan{steps: []step{{wait: make(chan struct{})}}})
	f := newFixture(t, h)
	res := f.send(pi, "hi")
	f.do("chat.abort", protocol.ChatAbort{RunID: res.RunID})
	close(h.gate)
	if d, _ := f.done(res.RunID); d.Status != protocol.ChatStatusAborted {
		t.Fatalf("%+v", d)
	}
}

type slowStart struct {
	*fakeHarness
	gate chan struct{}
}

func (s *slowStart) Start(req harness.RunRequest) (*harness.Run, error) {
	<-s.gate
	return s.fakeHarness.Start(req)
}

func TestChatAbnormalEndingsSavePartialAndDoNotRetry(t *testing.T) {
	h := newFake(pi)
	h.push(plan{steps: []step{text("失敗前1"), done(harness.Failed(protocol.ErrorCodeHarnessUnavailable, "異常終了", nil))}})
	h.push(plan{steps: []step{text("切断前2")}, drop: true})
	h.push(plan{err: harness.Errorf(harness.KindCLINotFound, "pi")})
	h.push(plan{err: harness.Errorf(harness.KindSpawn, "pi")})
	f := newFixture(t, h)
	cases := []struct {
		code  protocol.ErrorCode
		parts protocol.PartList
	}{
		{protocol.ErrorCodeHarnessUnavailable, protocol.PartList{{Kind: protocol.PartKindText, Text: "失敗前1"}}},
		{protocol.ErrorCodeHarnessUnavailable, protocol.PartList{{Kind: protocol.PartKindText, Text: "切断前2"}}},
		{protocol.ErrorCodeHarnessUnavailable, protocol.PartList{}},
		{protocol.ErrorCodeHarnessUnavailable, protocol.PartList{}},
	}
	for i, c := range cases {
		res := f.send(pi, "送信")
		d, env := f.done(res.RunID)
		if env.Seq == nil || d.Status != protocol.ChatStatusFailed || d.Error == nil || d.Error.Code != c.code {
			t.Fatalf("case %d: %+v", i, d)
		}
		f.finished(res.RunID)
		a := f.histLoad().Messages[0]
		if a.Status != protocol.HistStatusFailed || !reflect.DeepEqual(a.Parts, c.parts) {
			t.Fatalf("case %d: %+v", i, a)
		}
		// 自動で再送しない
		if n := len(h.requests()); n != i+1 {
			t.Fatalf("case %d: %d starts", i, n)
		}
	}
}

func TestChatSendRejectsWithoutCreatingHistory(t *testing.T) {
	h := newFake(pi)
	f := newFixture(t, h)
	check := func(name string, p protocol.ChatSend, code protocol.ErrorCode) {
		t.Helper()
		r := f.do("chat.send", p)
		if r.Error == nil || r.Error.Code != code {
			t.Fatalf("%s: %+v", name, r.Error)
		}
		if n := f.messageCount(); n != 0 {
			t.Fatalf("%s: %d messages", name, n)
		}
	}
	check("unregistered", f.sendReq(protocol.HarnessKind("unregistered"), "x"), protocol.ErrorCodeHarnessUnavailable)
	check("empty text", f.sendReq(pi, "  \n"), protocol.ErrorCodeInvalidParam)
	p := f.sendReq(pi, "x")
	p.Model = " "
	check("empty model", p, protocol.ErrorCodeInvalidParam)
	p = f.sendReq(pi, "x")
	p.SessionID = "01NONE"
	check("no session", p, protocol.ErrorCodeNotFound)
	os.RemoveAll(f.wt)
	check("no worktree", f.sendReq(pi, "x"), protocol.ErrorCodeNotFound)
	if len(h.requests()) != 0 {
		t.Fatal("harness must not start")
	}
}

func TestChatHarnessSwitchingKeepsContextPerHarness(t *testing.T) {
	p, c := newFake(pi), newFake(other)
	p.push(plan{steps: []step{{sid: "pi-100"}, done(harness.Completed(nil))}})
	c.push(plan{steps: []step{{sid: "other-200"}, done(harness.Completed(nil))}})
	f := newFixture(t, p, c)
	for i, want := range []struct {
		kind  protocol.HarnessKind
		fresh bool
	}{{pi, true}, {pi, false}, {other, true}, {other, false}} {
		res := f.send(want.kind, "x")
		if res.HarnessContextFresh != want.fresh {
			t.Fatalf("turn %d: fresh=%v", i, res.HarnessContextFresh)
		}
		f.finished(res.RunID)
	}
	if r := p.requests(); len(r) != 2 || r[0].SessionID != "" || r[1].SessionID != "pi-100" {
		t.Fatalf("%+v", r)
	}
	if r := c.requests(); len(r) != 2 || r[0].SessionID != "" || r[1].SessionID != "other-200" {
		t.Fatalf("%+v", r)
	}
	sess, _ := f.dc.Store.GetSession(context.Background(), f.sid)
	if sess.HarnessSessions[pi] != "pi-100" || sess.HarnessSessions[other] != "other-200" {
		t.Fatal(sess.HarnessSessions)
	}
}

func TestChatDoneCarriesChunkTruncation(t *testing.T) {
	h := newFake(pi)
	release := make(chan struct{})
	h.push(plan{steps: []step{text("x"), {wait: release}}})
	f := newFixture(t, h)
	res := f.send(pi, "hi")
	f.rec.SetTruncated(res.RunID)
	close(release)
	if d, _ := f.done(res.RunID); !d.Truncated {
		t.Fatal("truncated should be true")
	}
}

func TestChatSendRefusedWhileExclusive(t *testing.T) {
	h := newFake(pi)
	f := newFixture(t, h)
	release := f.dc.Gate.Exclusive(f.sid, time.Second)
	defer release()
	r := f.do("chat.send", f.sendReq(pi, "x"))
	if r.Error == nil || r.Error.Code != protocol.ErrorCodeInternal || f.messageCount() != 0 {
		t.Fatal(r.Error)
	}
}

func TestChatAbortSessionsAndWait(t *testing.T) {
	h := newFake(pi)
	h.push(plan{steps: []step{{wait: make(chan struct{})}}})
	stuck := make(chan struct{})
	h.push(plan{steps: []step{{wait: stuck}}, ignoreAbort: true})
	f := newFixture(t, h)
	res := f.send(pi, "x")
	if !f.chat.AbortSessionsAndWait([]string{f.sid}, 5*time.Second) {
		t.Fatal("should finish")
	}
	// 待ち終わった時点で chat.done は記録済み、一覧からも外れている
	if len(f.rec.OfType("chat.done")) != 1 || len(f.chat.ActiveRuns()) != 0 || !f.rec.Finished(res.RunID) {
		t.Fatal("chat.done should be recorded before returning")
	}
	// 中断に応じない実行は期限で false
	res = f.send(pi, "y")
	if f.chat.AbortSessionsAndWait([]string{f.sid}, 200*time.Millisecond) {
		t.Fatal("should time out")
	}
	// ほかのセッションだけなら待たない
	if !f.chat.AbortSessionsAndWait([]string{"02S"}, time.Second) {
		t.Fatal("other session should not wait")
	}
	close(stuck)
	f.finished(res.RunID)
}

func TestChatFileChangesAreSentOnceAfterDone(t *testing.T) {
	h := &writingHarness{fakeHarness: newFake(pi)}
	f := newFixture(t, h)
	f.dc.Watcher = filesvc.NewWatcher()
	res := f.send(pi, "書いて")
	f.done(res.RunID)
	envs := f.rec.WaitFor(t, 5*time.Second, func([]protocol.Envelope) bool { return len(f.rec.OfType("file.changed")) == 1 })
	var order []string
	for _, e := range envs {
		if e.Type == "chat.done" || e.Type == "file.changed" {
			order = append(order, e.Type)
		}
	}
	if strings.Join(order, ",") != "chat.done,file.changed" {
		t.Fatal(order)
	}
	c := dispatchtest.Decode[protocol.FileChanged](t, f.rec.OfType("file.changed")[0])
	if len(c.Changes) != 1 || c.Changes[0].Path != "made.txt" {
		t.Fatal(c.Changes)
	}
}

// writingHarness は実行の中でワークツリーにファイルを書く。
type writingHarness struct{ *fakeHarness }

func (w *writingHarness) Start(req harness.RunRequest) (*harness.Run, error) {
	if err := os.WriteFile(filepath.Join(req.Cwd, "made.txt"), []byte("x"), 0o644); err != nil {
		return nil, err
	}
	return w.fakeHarness.Start(req)
}

// ---- 巻き戻し ----

func TestRewindDeletesFromSeqAndResendsWithFreshContext(t *testing.T) {
	p, c := newFake(pi), newFake(other)
	p.push(plan{steps: []step{{sid: "pi-1"}, text("最初"), done(harness.Completed(nil))}})
	c.push(plan{steps: []step{{sid: "other-1"}, text("消える"), done(harness.Completed(nil))}})
	p.push(plan{steps: []step{{sid: "pi-2"}, text("やり直し"), done(harness.Completed(nil))}})
	p.push(plan{steps: []step{text("続き"), done(harness.Completed(nil))}})
	c.push(plan{steps: []step{{sid: "other-2"}, done(harness.Completed(nil))}})
	f := newFixture(t, p, c)
	ctx := context.Background()

	f.finished(f.send(pi, "残す").RunID)    // 1, 2
	f.finished(f.send(other, "消す").RunID) // 3, 4
	sh := f.do("shell.exec", protocol.ShellExec{SessionID: f.sid, Command: "printf gone"})
	shellRun := dispatchtest.Decode[protocol.ShellExecResponse](t, sh).RunID
	f.rec.WaitFor(t, 5*time.Second, func(envs []protocol.Envelope) bool {
		for _, e := range f.rec.OfType("shell.exit") {
			if dispatchtest.Decode[protocol.ShellExit](t, e).RunID == shellRun {
				return true
			}
		}
		return false
	}) // 5
	before, _ := f.dc.Store.GetSession(ctx, f.sid)

	rw := f.sendReq(pi, "やり直す")
	rw.RewindFromSeq = ptr(uint64(3))
	res := f.sendWith(rw)
	if !res.HarnessContextFresh {
		t.Fatal("rewind should be fresh")
	}
	f.finished(res.RunID)
	if r := p.requests(); r[1].SessionID != "" {
		t.Fatal("rewind must start a new conversation")
	}
	hist := f.histLoad()
	var seqs []uint64
	for _, m := range hist.Messages {
		seqs = append(seqs, m.Seq)
	}
	// 3〜5 は消え、last_seq は戻さない（6, 7 が新しい発言）
	if !reflect.DeepEqual(seqs, []uint64{7, 6, 2, 1}) || hist.Messages[1].Content != "やり直す" || hist.Messages[0].Parts[0].Text != "やり直し" {
		t.Fatalf("%v %+v", seqs, hist.Messages)
	}
	if out, _, _ := f.dc.Store.ReadShellOutputPage(ctx, f.sid, 5, 0, 1024); len(out) != 0 {
		t.Fatal("shell output should be deleted")
	}
	after, _ := f.dc.Store.GetSession(ctx, f.sid)
	if after.RewindGeneration != before.RewindGeneration+1 || after.HarnessSessions[pi] != "pi-2" || after.HarnessSessions[other] != "" {
		t.Fatalf("%+v", after)
	}
	// 同じハーネスは新しい会話を続け、もう一方は会話を忘れている
	r := f.send(pi, "続けて")
	if r.HarnessContextFresh {
		t.Fatal("pi should continue")
	}
	f.finished(r.RunID)
	if reqs := p.requests(); reqs[2].SessionID != "pi-2" {
		t.Fatalf("%+v", reqs[2])
	}
	r = f.send(other, "other")
	if !r.HarnessContextFresh {
		t.Fatal("other should be fresh after rewind")
	}
	f.finished(r.RunID)
}

func TestRewindAbortsRunningChatAndShellFirst(t *testing.T) {
	h := newFake(pi)
	h.push(plan{steps: []step{{sid: "old"}, text("途中"), {wait: make(chan struct{})}}})
	f := newFixture(t, h)
	old := f.send(pi, "最初") // 1, 2
	waitFor(t, func() bool { return len(f.chunks(old.RunID)) == 1 })
	sh := f.do("shell.exec", protocol.ShellExec{SessionID: f.sid, Command: "sleep 30"})
	shellRun := dispatchtest.Decode[protocol.ShellExecResponse](t, sh).RunID // 3

	rw := f.sendReq(pi, "やり直す")
	rw.RewindFromSeq = ptr(uint64(1))
	res := f.sendWith(rw)
	// 応答より前に、古い実行の chat.done と shell.exit が記録されている
	if d, _ := f.done(old.RunID); d.Status != protocol.ChatStatusAborted {
		t.Fatalf("%+v", d)
	}
	exits := f.rec.OfType("shell.exit")
	if len(exits) != 1 || dispatchtest.Decode[protocol.ShellExit](t, exits[0]).RunID != shellRun {
		t.Fatal("shell should be aborted before rewinding")
	}
	f.finished(res.RunID)
	hist := f.histLoad()
	if len(hist.Messages) != 2 || hist.Messages[0].Seq != 5 || hist.Messages[1].Seq != 4 {
		t.Fatalf("%+v", hist.Messages)
	}
	// 古い実行が後から会話 ID を書き戻していない
	sess, _ := f.dc.Store.GetSession(context.Background(), f.sid)
	if sess.HarnessSessions[pi] != "" {
		t.Fatal(sess.HarnessSessions)
	}
}

func TestRewindRejectsInvalidSeqWithoutAbortingOrDeleting(t *testing.T) {
	h := newFake(pi)
	h.push(plan{steps: []step{done(harness.Completed(nil))}})
	h.push(plan{steps: []step{{wait: make(chan struct{})}}})
	f := newFixture(t, h)
	ctx := context.Background()
	f.finished(f.send(pi, "最初").RunID) // 1, 2
	sh := f.do("shell.exec", protocol.ShellExec{SessionID: f.sid, Command: "true"})
	if sh.Error != nil {
		t.Fatal(sh.Error)
	} // 3
	f.rec.WaitFor(t, 5*time.Second, func([]protocol.Envelope) bool { return len(f.rec.OfType("shell.exit")) == 1 })
	// 別のセッションにしかない seq
	if _, err := f.dc.Store.CreateSession(ctx, testRepo, "other", "02S", f.wt, 0); err != nil {
		t.Fatal(err)
	}
	for range 7 {
		f.dc.Store.AppendMessage(ctx, "02S", store.NewMessage{Role: protocol.HistRoleUser, Kind: protocol.HistKindChat, Content: "o", Status: protocol.HistStatusComplete})
	}
	running := f.send(pi, "実行中") // 4, 5

	for _, c := range []struct {
		seq  uint64
		code protocol.ErrorCode
	}{
		{0, protocol.ErrorCodeInvalidParam},
		{2, protocol.ErrorCodeInvalidParam}, // assistant
		{3, protocol.ErrorCodeInvalidParam}, // shell
		{99, protocol.ErrorCodeNotFound},
		{6, protocol.ErrorCodeNotFound}, // 02S にしかない
	} {
		rw := f.sendReq(pi, "x")
		rw.RewindFromSeq = ptr(c.seq)
		r := f.do("chat.send", rw)
		if r.Error == nil || r.Error.Code != c.code {
			t.Fatalf("seq %d: %+v", c.seq, r.Error)
		}
	}
	if f.messageCount() != 5 || len(f.chat.ActiveRuns()) != 1 || h.abortCount() != 0 {
		t.Fatal("nothing should be aborted or deleted")
	}
	f.do("chat.abort", protocol.ChatAbort{RunID: running.RunID})
	f.finished(running.RunID)
}

func TestRewindFailsAndKeepsHistoryWhenAbortTimesOut(t *testing.T) {
	h := newFake(pi)
	stuck := make(chan struct{})
	h.push(plan{steps: []step{{sid: "keep"}, {wait: stuck}}, ignoreAbort: true})
	f := newFixture(t, h)
	f.chat.rewindAbortTimeout = 300 * time.Millisecond
	ctx := context.Background()
	old := f.send(pi, "最初")
	waitFor(t, func() bool {
		s, _ := f.dc.Store.GetSession(ctx, f.sid)
		return s.HarnessSessions[pi] == "keep"
	})
	before, _ := f.dc.Store.GetSession(ctx, f.sid)

	rw := f.sendReq(pi, "やり直す")
	rw.RewindFromSeq = ptr(uint64(1))
	r := f.do("chat.send", rw)
	if r.Error == nil || r.Error.Code != protocol.ErrorCodeInternal {
		t.Fatal(r.Error)
	}
	after, _ := f.dc.Store.GetSession(ctx, f.sid)
	if f.messageCount() != 2 || after.RewindGeneration != before.RewindGeneration || after.HarnessSessions[pi] != "keep" {
		t.Fatalf("history must be kept: %+v", after)
	}
	// 失敗したあとは排他を返しているので、ふつうの送信はできる
	close(stuck)
	f.finished(old.RunID)
	f.finished(f.send(pi, "次").RunID)
}

func TestRewindFailsWhenShellAbortTimesOut(t *testing.T) {
	h := newFake(pi)
	f := newFixture(t, h)
	f.chat.rewindAbortTimeout = 300 * time.Millisecond
	f.finished(f.send(pi, "最初").RunID) // 1, 2
	// SIGINT・SIGKILL のあとも出力のパイプを握り続ける子は、シェルの終わりを遅らせる
	f.dc.AddRunControl(stuckControl{})
	rw := f.sendReq(pi, "やり直す")
	rw.RewindFromSeq = ptr(uint64(1))
	r := f.do("chat.send", rw)
	if r.Error == nil || r.Error.Code != protocol.ErrorCodeInternal || f.messageCount() != 2 {
		t.Fatal(r.Error)
	}
}

// stuckControl は中断が終わらない実行の口。
type stuckControl struct{}

func (stuckControl) AbortSessionsAndWait([]string, time.Duration) bool { return false }

func TestRewindWaitsForInFlightStartAndBlocksNewRuns(t *testing.T) {
	h := newFake(pi)
	f := newFixture(t, h)
	f.finished(f.send(pi, "最初").RunID) // 1, 2
	// 開始の途中（一覧に載る前）の実行があれば、巻き戻しはそれが載り終わるのを待つ
	startRelease := f.dc.Gate.TryStart(f.sid)
	rw := f.sendReq(pi, "やり直す")
	rw.RewindFromSeq = ptr(uint64(1))
	replied := make(chan protocol.Envelope, 1)
	go func() {
		req := dispatchtest.Req("chat.send", rw)
		f.chat.Handle(context.Background(), req)
		r, _ := f.rec.Reply(req.ID)
		replied <- r
	}()
	time.Sleep(200 * time.Millisecond)
	select {
	case <-replied:
		t.Fatal("rewind should wait for the in-flight start")
	default:
	}
	startRelease()
	if r := <-replied; r.Error != nil {
		t.Fatal(r.Error)
	}
}

func compactionStep(summary string) step {
	before := uint64(100)
	return step{part: &protocol.Part{Kind: protocol.PartKindCompaction, Reason: protocol.CompactionManual, Summary: summary, TokensBefore: &before}}
}

func TestChatCompactNeedsConversationAndSavesCompactionPart(t *testing.T) {
	h := newFake(pi)
	f := newFixture(t, h)
	req := protocol.ChatCompact{SessionID: f.sid, Harness: pi, Model: "gpt-5"}

	// まだ Pi との会話が無ければ断り、履歴も作らない
	if r := f.do("chat.compact", req); r.Error == nil || r.Error.Code != protocol.ErrorCodeInvalidParam {
		t.Fatalf("%+v", r)
	}
	if f.messageCount() != 0 {
		t.Fatal("history must stay empty")
	}

	h.push(plan{steps: []step{{sid: "pi-sess-1"}, text("やあ"), done(harness.Completed(nil))}})
	first := f.send(pi, "hi")
	f.finished(first.RunID)

	h.push(plan{steps: []step{compactionStep("これまでの要約"), done(harness.Completed(nil))}})
	instr := "  コードに絞る  "
	effort := "low"
	req.Instructions, req.Effort = &instr, &effort
	r := f.do("chat.compact", req)
	if r.Error != nil {
		t.Fatalf("%+v", r.Error)
	}
	res := dispatchtest.Decode[protocol.ChatCompactResponse](t, r)
	d, _ := f.done(res.RunID)
	if d.Status != protocol.ChatStatusCompleted {
		t.Fatalf("%+v", d)
	}
	f.finished(res.RunID)
	if got := f.chunks(res.RunID); len(got) != 1 || got[0].Kind != protocol.PartKindCompaction {
		t.Fatalf("%+v", got)
	}
	if r := h.requests()[1]; !r.Compact || r.SessionID != "pi-sess-1" || r.Instructions != "コードに絞る" || r.Text != "" || r.Model != "gpt-5" || r.Effort != "low" {
		t.Fatalf("%+v", r)
	}
	hist := f.histLoad()
	if len(hist.Messages) != 3 {
		t.Fatalf("%+v", hist.Messages)
	}
	c := hist.Messages[0]
	if c.Role != protocol.HistRoleAssistant || c.Kind != protocol.HistKindCompact || c.Status != protocol.HistStatusComplete || c.Content != "コードに絞る" ||
		len(c.Parts) != 1 || c.Parts[0].Summary != "これまでの要約" || *c.Parts[0].TokensBefore != 100 || c.Parts[0].Reason != protocol.CompactionManual {
		t.Fatalf("%+v", c)
	}
}

func TestChatCompactRefusedWhileRunning(t *testing.T) {
	h := newFake(pi)
	f := newFixture(t, h)
	h.push(plan{steps: []step{{sid: "pi-sess-1"}, done(harness.Completed(nil))}})
	f.finished(f.send(pi, "hi").RunID)

	release := make(chan struct{})
	h.push(plan{steps: []step{{wait: release}}})
	running := f.send(pi, "続けて")
	r := f.do("chat.compact", protocol.ChatCompact{SessionID: f.sid, Harness: pi, Model: "gpt-5"})
	if r.Error == nil || r.Error.Code != protocol.ErrorCodeInvalidParam {
		t.Fatalf("%+v", r)
	}
	close(release)
	f.finished(running.RunID)
}

func TestChatCompactCanBeAborted(t *testing.T) {
	h := newFake(pi)
	f := newFixture(t, h)
	h.push(plan{steps: []step{{sid: "pi-sess-1"}, done(harness.Completed(nil))}})
	f.finished(f.send(pi, "hi").RunID)

	h.push(plan{steps: []step{{wait: make(chan struct{})}}})
	r := f.do("chat.compact", protocol.ChatCompact{SessionID: f.sid, Harness: pi, Model: "gpt-5"})
	res := dispatchtest.Decode[protocol.ChatCompactResponse](t, r)
	f.do("chat.abort", protocol.ChatAbort{RunID: res.RunID})
	d, _ := f.done(res.RunID)
	if d.Status != protocol.ChatStatusAborted {
		t.Fatalf("%+v", d)
	}
	f.finished(res.RunID)
	if m := f.histLoad().Messages[0]; m.Kind != protocol.HistKindCompact || m.Status != protocol.HistStatusInterrupted {
		t.Fatalf("%+v", m)
	}
}

func TestChatSendSavesImagesAndPassesPaths(t *testing.T) {
	h := newFake(pi)
	f := newFixture(t, h)
	f.dc.Attach = attach.Dir{Root: t.TempDir()}
	png := base64.StdEncoding.EncodeToString([]byte("\x89PNG\r\n\x1a\nx"))
	p := f.sendReq(pi, "")
	p.Images = []protocol.ChatImage{{MimeType: "image/png", Data: png}}
	res := f.sendWith(p)
	f.finished(res.RunID)
	reqs := h.requests()
	if len(reqs) != 1 || !strings.HasPrefix(reqs[0].Text, attach.LinePrefix) {
		t.Fatalf("%+v", reqs)
	}
	path := strings.TrimSuffix(strings.TrimPrefix(reqs[0].Text, attach.LinePrefix), "]")
	if filepath.Dir(path) != filepath.Join(f.dc.Attach.Root, f.sid) {
		t.Fatalf("path = %s", path)
	}
	if _, err := os.Stat(path); err != nil {
		t.Fatal(err)
	}
	// 履歴の自分の発言にも同じ本文が残る
	hist := f.histLoad()
	if got := hist.Messages[len(hist.Messages)-1]; got.Role != protocol.HistRoleUser || got.Content != reqs[0].Text {
		t.Fatalf("%+v", got)
	}

	// 不正な画像は INVALID_PARAM で、ハーネスも履歴も動かない
	p.Images = []protocol.ChatImage{{MimeType: "image/png", Data: base64.StdEncoding.EncodeToString([]byte("nope"))}}
	if r := f.do("chat.send", p); r.Error == nil || r.Error.Code != protocol.ErrorCodeInvalidParam {
		t.Fatalf("%+v", r.Error)
	}
	if len(h.requests()) != 1 {
		t.Fatal("harness must not start")
	}
}
