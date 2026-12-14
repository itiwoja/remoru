package session

import (
	"context"
	"sync"
	"testing"
	"time"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/host/internal/dispatch/dispatchtest"
	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/host/internal/shell"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

// step は偽のハーネスが 1 回の実行で行うこと。どれか 1 つだけ入れる。
type step struct {
	part *protocol.Part
	sid  string
	done *harness.Done
	// wait が閉じるまで待つ。中断されたら Aborted で終わる（ignoreAbort なら中断を無視して待ち続ける）
	wait chan struct{}
	// sleep だけ待つ
	sleep time.Duration
}

// plan は Start 1 回ぶん。err なら Start が失敗する。drop なら Done を送らずに閉じる。
type plan struct {
	steps       []step
	err         error
	drop        bool
	ignoreAbort bool
}

type fakeHarness struct {
	kind protocol.HarnessKind

	mu     sync.Mutex
	plans  []plan
	reqs   []harness.RunRequest
	aborts int
}

func newFake(kind protocol.HarnessKind) *fakeHarness {
	return &fakeHarness{kind: kind}
}

func (f *fakeHarness) push(p plan) {
	f.mu.Lock()
	f.plans = append(f.plans, p)
	f.mu.Unlock()
}

func (f *fakeHarness) requests() []harness.RunRequest {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]harness.RunRequest(nil), f.reqs...)
}

func (f *fakeHarness) abortCount() int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.aborts
}

func (f *fakeHarness) Kind() protocol.HarnessKind { return f.kind }
func (f *fakeHarness) Models(context.Context) ([]protocol.AiModel, error) {
	return nil, nil
}
func (f *fakeHarness) Commands(context.Context, string) ([]protocol.AiCommand, error) {
	return nil, nil
}
func (f *fakeHarness) Resume(context.Context, string) (string, error) {
	return "resumed-session", nil
}
func (f *fakeHarness) Providers(context.Context) (protocol.AiProvidersResponse, error) {
	return protocol.AiProvidersResponse{}, nil
}
func (f *fakeHarness) SaveProvider(context.Context, protocol.AiProviderSave) error { return nil }
func (f *fakeHarness) DeleteProvider(context.Context, string) error                { return nil }
func (f *fakeHarness) Login(context.Context, string, harness.LoginIO) error {
	return harness.Errorf(harness.KindInvalidParam, "unused")
}
func (f *fakeHarness) Usage(context.Context) ([]protocol.AiProviderUsage, error) {
	return []protocol.AiProviderUsage{}, nil
}
func (f *fakeHarness) Start(req harness.RunRequest) (*harness.Run, error) {
	f.mu.Lock()
	f.reqs = append(f.reqs, req)
	var p plan
	if len(f.plans) > 0 {
		p = f.plans[0]
		f.plans = f.plans[1:]
	} else {
		p = plan{steps: []step{{done: ptr(harness.Completed(nil))}}}
	}
	f.mu.Unlock()
	if p.err != nil {
		return nil, p.err
	}
	if p.drop {
		events := make(chan harness.Event, len(p.steps))
		for _, s := range p.steps {
			if s.part != nil {
				events <- harness.Event{Part: s.part}
			}
		}
		close(events)
		done := make(chan harness.Done)
		close(done)
		return &harness.Run{Events: events, Done: done}, nil
	}
	run, w := harness.NewRun()
	go f.play(w, p)
	return run, nil
}

func (f *fakeHarness) play(w *harness.RunWriter, p plan) {
	aborted := w.Aborted()
	if p.ignoreAbort {
		aborted = nil
	}
	onAbort := func() {
		f.mu.Lock()
		f.aborts++
		f.mu.Unlock()
		w.Finish(harness.Aborted(nil))
	}
	for _, s := range p.steps {
		switch {
		case s.wait != nil:
			select {
			case <-s.wait:
			case <-aborted:
				onAbort()
				return
			}
		case s.sleep > 0:
			select {
			case <-time.After(s.sleep):
			case <-aborted:
				onAbort()
				return
			}
		case s.part != nil:
			if !w.Send(harness.Event{Part: s.part}) && !p.ignoreAbort {
				onAbort()
				return
			}
		case s.sid != "":
			w.Send(harness.Event{SessionID: s.sid})
		case s.done != nil:
			w.Finish(*s.done)
			return
		}
	}
	w.Finish(harness.Completed(nil))
}

func ptr[T any](v T) *T { return &v }

func text(s string) step { return step{part: &protocol.Part{Kind: protocol.PartKindText, Text: s}} }
func tool(id, name, summary string, st protocol.ToolState) step {
	return step{part: &protocol.Part{Kind: protocol.PartKindTool, ToolID: id, Name: name, Summary: summary, State: st}}
}
func fileEdit(path string, added, removed uint64) step {
	return step{part: &protocol.Part{Kind: protocol.PartKindFileEdit, Path: path, Added: added, Removed: removed}}
}
func done(d harness.Done) step { return step{done: &d} }

type harnessList []harness.Harness

func (l harnessList) Get(kind protocol.HarnessKind) harness.Harness {
	for _, h := range l {
		if h.Kind() == kind {
			return h
		}
	}
	return nil
}

// fixture はセッション 1 つ（ワークツリーは一時フォルダ）と、chat・hist・shell を用意したもの。
type fixture struct {
	t     *testing.T
	dc    *dispatch.Context
	rec   *dispatchtest.Recorder
	chat  *Chat
	hist  *Hist
	shell *shell.Runner
	wt    string
	sid   string
}

const testRepo = "01R"

func newFixture(t *testing.T, hs ...harness.Harness) *fixture {
	t.Helper()
	dc, rec := dispatchtest.Setup(t)
	ctx := context.Background()
	wt := t.TempDir()
	if err := dc.Store.PutRepo(ctx, store.Repo{ID: testRepo, Name: "r", Path: wt, CloneState: protocol.RepoStatusReady, DefaultHarness: protocol.HarnessKindPi}); err != nil {
		t.Fatal(err)
	}
	if _, err := dc.Store.CreateSession(ctx, testRepo, "main", "01S", wt, 0); err != nil {
		t.Fatal(err)
	}
	f := &fixture{t: t, dc: dc, rec: rec, wt: wt, sid: "01S"}
	f.shell = shell.New(dc)
	f.chat = NewChat(dc, harnessList(hs))
	f.hist = NewHist(dc)
	t.Cleanup(func() { dc.AbortRunsAndWait([]string{"01S", "02S"}, 10*time.Second) })
	return f
}

// do はリクエストを処理して応答を返す。
func (f *fixture) do(typ string, data any) protocol.Envelope {
	f.t.Helper()
	req := dispatchtest.Req(typ, data)
	switch prefixOf(typ) {
	case "chat":
		f.chat.Handle(context.Background(), req)
	case "hist":
		f.hist.Handle(context.Background(), req)
	case "shell":
		f.shell.Handle(context.Background(), req)
	}
	r, ok := f.rec.Reply(req.ID)
	if !ok {
		f.t.Fatalf("no reply to %s", typ)
	}
	return r
}

func (f *fixture) sendReq(kind protocol.HarnessKind, text string) protocol.ChatSend {
	return protocol.ChatSend{SessionID: f.sid, Harness: kind, Model: "gpt-5", Text: text}
}

// send は chat.send を送り、成功の応答を返す。
func (f *fixture) send(kind protocol.HarnessKind, text string) protocol.ChatSendResponse {
	f.t.Helper()
	return f.sendWith(f.sendReq(kind, text))
}

func (f *fixture) sendWith(p protocol.ChatSend) protocol.ChatSendResponse {
	f.t.Helper()
	r := f.do("chat.send", p)
	if r.Error != nil {
		f.t.Fatalf("chat.send: %+v", r.Error)
	}
	return dispatchtest.Decode[protocol.ChatSendResponse](f.t, r)
}

// done は runId の chat.done（★）を待つ。
func (f *fixture) done(runID string) (protocol.ChatDone, protocol.Envelope) {
	f.t.Helper()
	var out protocol.ChatDone
	var env protocol.Envelope
	f.rec.WaitFor(f.t, 5*time.Second, func(envs []protocol.Envelope) bool {
		for _, e := range envs {
			if e.Type == "chat.done" {
				d := dispatchtest.Decode[protocol.ChatDone](f.t, e)
				if d.RunID == runID {
					out, env = d, e
					return true
				}
			}
		}
		return false
	})
	return out, env
}

// finished は runId の実行が chat.done を送り終えて一覧から外れるのを待つ。
func (f *fixture) finished(runID string) {
	f.t.Helper()
	f.done(runID)
	waitFor(f.t, func() bool {
		for _, r := range f.chat.ActiveRuns() {
			if r.RunID == runID {
				return false
			}
		}
		return f.rec.Finished(runID)
	})
}

func (f *fixture) chunks(runID string) []protocol.Part {
	var out []protocol.Part
	for _, e := range f.rec.OfType("chat.chunk") {
		c := dispatchtest.Decode[protocol.ChatChunk](f.t, e)
		if c.RunID == runID {
			out = append(out, c.Part)
		}
	}
	return out
}

func (f *fixture) histLoad() protocol.HistLoadResponse {
	f.t.Helper()
	r := f.do("hist.load", protocol.HistLoad{SessionID: f.sid})
	if r.Error != nil {
		f.t.Fatalf("hist.load: %+v", r.Error)
	}
	return dispatchtest.Decode[protocol.HistLoadResponse](f.t, r)
}

func (f *fixture) messageCount() int {
	f.t.Helper()
	p, err := f.dc.Store.ListMessagesLatest(context.Background(), f.sid, 1000)
	if err != nil {
		f.t.Fatal(err)
	}
	return len(p.Messages)
}
