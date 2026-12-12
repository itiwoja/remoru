package dispatch

import (
	"sync/atomic"
	"testing"
	"time"
)

func TestTryStartRefusedWhileExclusive(t *testing.T) {
	g := NewSessionGate()
	rel := g.Exclusive("s", time.Second)
	if rel == nil {
		t.Fatal("exclusive")
	}
	if g.TryStart("s") != nil {
		t.Fatal("start must be refused while exclusive")
	}
	if r := g.TryStart("other"); r == nil {
		t.Fatal("other sessions are independent")
	} else {
		r()
	}
	rel()
	r := g.TryStart("s")
	if r == nil {
		t.Fatal("start after release")
	}
	r()
	r() // 2 回呼んでもよい
	if len(g.entries) != 0 {
		t.Fatalf("entries left: %v", g.entries)
	}
}

func TestExclusiveWaitsForStarting(t *testing.T) {
	g := NewSessionGate()
	start := g.TryStart("s")
	var got atomic.Bool
	done := make(chan struct{})
	go func() {
		if rel := g.Exclusive("s", 2*time.Second); rel != nil {
			got.Store(true)
			rel()
		}
		close(done)
	}()
	time.Sleep(50 * time.Millisecond)
	if got.Load() {
		t.Fatal("exclusive must wait for starting runs")
	}
	if g.TryStart("s") != nil {
		t.Fatal("new starts are refused while waiting")
	}
	start()
	<-done
	if !got.Load() {
		t.Fatal("exclusive should be granted")
	}
}

func TestExclusiveTimesOutAndRestores(t *testing.T) {
	g := NewSessionGate()
	start := g.TryStart("s")
	if g.Exclusive("s", 50*time.Millisecond) != nil {
		t.Fatal("should time out")
	}
	start()
	if r := g.TryStart("s"); r == nil {
		t.Fatal("timeout must restore the gate")
	} else {
		r()
	}
	a := g.Exclusive("s", time.Second)
	if g.Exclusive("s", 50*time.Millisecond) != nil {
		t.Fatal("second exclusive should time out")
	}
	a()
	if len(g.entries) != 0 {
		t.Fatal("entries left")
	}
}
