package session

import (
	"context"
	"sync"
	"testing"
	"time"

	"github.com/itiwoja/remoru/internal/dispatch/dispatchtest"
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
