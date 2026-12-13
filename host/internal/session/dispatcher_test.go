package session

import (
	"context"
	"sync"
	"testing"
	"time"

	"github.com/itiwoja/remoru/host/internal/dispatch/dispatchtest"
	"github.com/itiwoja/remoru/internal/protocol"
)

type recordingHandler struct {
	mu    sync.Mutex
	order []string
	block chan struct{}
}

func (h *recordingHandler) Handle(_ context.Context, req protocol.Envelope) {
	if req.Type == "repo.panic" {
		panic("boom")
	}
	if req.Type == "repo.block" && h.block != nil {
		<-h.block
	}
	h.mu.Lock()
	h.order = append(h.order, req.Type)
	h.mu.Unlock()
}

func (h *recordingHandler) got() []string {
	h.mu.Lock()
	defer h.mu.Unlock()
	return append([]string(nil), h.order...)
}

func TestSerialQueueKeepsOrderAndDoesNotBlockParallel(t *testing.T) {
	dc, rec := dispatchtest.Setup(t)
	d := NewDispatcher(dc)
	repo := &recordingHandler{block: make(chan struct{})}
	shell := &recordingHandler{}
	d.Serial("repo", repo)
	d.Parallel("shell", shell)
	in := make(chan protocol.Envelope)
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() { d.Run(ctx, in); close(done) }()

	in <- dispatchtest.Req("repo.block", nil)
	in <- dispatchtest.Req("repo.second", nil)
	in <- dispatchtest.Req("shell.exec", nil)
	waitFor(t, func() bool { return len(shell.got()) == 1 })
	if len(repo.got()) != 0 {
		t.Fatal("serial work should still be blocked")
	}
	close(repo.block)
	waitFor(t, func() bool { return len(repo.got()) == 2 })
	if g := repo.got(); g[0] != "repo.block" || g[1] != "repo.second" {
		t.Fatal(g)
	}
	// panic しても列は続く
	p := dispatchtest.Req("repo.panic", nil)
	in <- p
	in <- dispatchtest.Req("repo.after", nil)
	waitFor(t, func() bool { return len(repo.got()) == 3 })
	if r, ok := rec.Reply(p.ID); !ok || r.Error == nil || r.Error.Code != protocol.ErrorCodeInternal {
		t.Fatal("panic should be answered with INTERNAL")
	}
	// 知らない領域
	c := dispatchtest.Req("chat.send", nil)
	in <- c
	waitFor(t, func() bool { _, ok := rec.Reply(c.ID); return ok })
	cancel()
	<-done
}

func waitFor(t *testing.T, cond func() bool) {
	t.Helper()
	for range 300 {
		if cond() {
			return
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatal("timed out")
}

// chat.send は repo.*・tree.* と同じ列に並び、サインインの確認を待つあいだも chat.abort はその場で処理する。
func TestChatSendIsSerialButChatAbortIsNot(t *testing.T) {
	dc, rec := dispatchtest.Setup(t)
	d := NewDispatcher(dc)
	repo := &recordingHandler{}
	chat := &recordingHandler{block: make(chan struct{})}
	d.Serial("tree", repo)
	d.SerialType("chat.send", blockingSend{chat})
	d.Parallel("chat", chat)
	in := make(chan protocol.Envelope)
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() { d.Run(ctx, in); close(done) }()

	in <- dispatchtest.Req("chat.send", nil)
	in <- dispatchtest.Req("tree.delete", nil)
	in <- dispatchtest.Req("chat.abort", nil)
	waitFor(t, func() bool { return len(chat.got()) == 1 })
	if g := chat.got(); g[0] != "chat.abort" || len(repo.got()) != 0 {
		t.Fatal(g, repo.got())
	}
	close(chat.block)
	waitFor(t, func() bool { return len(repo.got()) == 1 && len(chat.got()) == 2 })
	if g := chat.got(); g[1] != "chat.send" {
		t.Fatal(g)
	}
	// 知らない type は INVALID_PARAM
	u := dispatchtest.Req("nope.x", nil)
	in <- u
	waitFor(t, func() bool { _, ok := rec.Reply(u.ID); return ok })
	if r, _ := rec.Reply(u.ID); r.Error == nil || r.Error.Code != protocol.ErrorCodeInvalidParam {
		t.Fatal(r.Error)
	}
	cancel()
	<-done
}

// blockingSend は chat.send のサインイン確認が詰まっている様子をまねる。
type blockingSend struct{ h *recordingHandler }

func (b blockingSend) Handle(ctx context.Context, req protocol.Envelope) {
	<-b.h.block
	b.h.Handle(ctx, req)
}
