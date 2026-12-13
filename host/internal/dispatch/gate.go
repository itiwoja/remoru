package dispatch

import (
	"sync"
	"time"
)

// SessionGate はセッションごとの「実行の開始」と「排他（巻き戻し・削除）」の取り合いを管理する。
//
// 実行は TryStart で開始の枠を取り、実行中の一覧に登録し終えたら放す。排他を取る側は
// 先に開始を止めてから、開始の途中のものが登録し終わるのを待つ。こうして、一覧に
// 載る前の実行が中断の対象から漏れることを防ぐ。
type SessionGate struct {
	mu      sync.Mutex
	entries map[string]*gateEntry
}

type gateEntry struct {
	starting  int
	exclusive bool
	changed   chan struct{} // 状態が変わるたびに閉じて作り直す
}

// NewSessionGate は SessionGate を作る。
func NewSessionGate() *SessionGate { return &SessionGate{entries: map[string]*gateEntry{}} }

func (g *SessionGate) entry(id string) *gateEntry {
	e := g.entries[id]
	if e == nil {
		e = &gateEntry{changed: make(chan struct{})}
		g.entries[id] = e
	}
	return e
}

func (g *SessionGate) notify(id string, e *gateEntry) {
	close(e.changed)
	e.changed = make(chan struct{})
	if e.starting == 0 && !e.exclusive {
		delete(g.entries, id)
	}
}

// TryStart は開始の枠を取る。排他中なら nil。返した関数で放す（何回呼んでもよい）。
func (g *SessionGate) TryStart(id string) func() {
	g.mu.Lock()
	defer g.mu.Unlock()
	e := g.entry(id)
	if e.exclusive {
		return nil
	}
	e.starting++
	var once sync.Once
	return func() {
		once.Do(func() {
			g.mu.Lock()
			defer g.mu.Unlock()
			e.starting--
			g.notify(id, e)
		})
	}
}

// Exclusive は排他を取り、開始の途中のものが終わるまで待つ。timeout までに取れなければ nil。
func (g *SessionGate) Exclusive(id string, timeout time.Duration) func() {
	deadline := time.NewTimer(timeout)
	defer deadline.Stop()
	g.mu.Lock()
	e := g.entry(id)
	// 1. 排他の旗を立てる
	for e.exclusive {
		ch := e.changed
		g.mu.Unlock()
		select {
		case <-ch:
		case <-deadline.C:
			return nil
		}
		g.mu.Lock()
		e = g.entry(id)
	}
	e.exclusive = true
	release := func() {
		g.mu.Lock()
		defer g.mu.Unlock()
		e.exclusive = false
		g.notify(id, e)
	}
	// 2. 開始の途中のものを待つ
	for e.starting > 0 {
		ch := e.changed
		g.mu.Unlock()
		select {
		case <-ch:
		case <-deadline.C:
			release()
			return nil
		}
		g.mu.Lock()
	}
	g.mu.Unlock()
	var once sync.Once
	return func() { once.Do(release) }
}
