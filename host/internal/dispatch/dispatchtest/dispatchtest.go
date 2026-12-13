// Package dispatchtest はテスト用の送り口（dispatch.Out）。送ったものを順に記録する。
package dispatchtest

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"path/filepath"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

// Recorder は dispatch.Out を満たし、送ったエンベロープを記録する。
type Recorder struct {
	st   *store.Store
	n    atomic.Uint64
	mu   sync.Mutex
	sent []protocol.Envelope
	// 実行ごとの chunk の数と、捨てた実行
	finished  map[string]bool
	truncated map[string]bool
	status    int
	notify    chan struct{}
}

// New は Recorder を作る。
func New(st *store.Store) *Recorder {
	return &Recorder{st: st, finished: map[string]bool{}, truncated: map[string]bool{}, notify: make(chan struct{}, 1)}
}

// Setup は一時フォルダの DB と、Recorder を送り口にした dispatch.Context を作る。
func Setup(t testing.TB) (*dispatch.Context, *Recorder) {
	t.Helper()
	st, err := store.Open(context.Background(), filepath.Join(t.TempDir(), "remoru.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { st.Close() })
	rec := New(st)
	return dispatch.New(st, rec), rec
}

func (r *Recorder) env(typ string, ref *string, seq *uint64, data any, e *protocol.ErrorBody) protocol.Envelope {
	var raw jsontext.Value
	if data != nil {
		if v, ok := data.(jsontext.Value); ok {
			raw = v
		} else {
			b, err := json.Marshal(data)
			if err != nil {
				panic(err)
			}
			raw = b
		}
	}
	return protocol.Envelope{V: protocol.ProtocolVersion, ID: fmt.Sprintf("h-%06d", r.n.Add(1)), Type: typ, Ref: ref, Seq: seq, Data: raw, Error: e}
}

func (r *Recorder) Response(req protocol.Envelope, data any, e *protocol.ErrorBody) protocol.Envelope {
	ref := req.ID
	if e != nil {
		data = nil
	}
	return r.env(req.Type, &ref, nil, data, e)
}

func (r *Recorder) Event(typ string, data any) protocol.Envelope {
	return r.env(typ, nil, nil, data, nil)
}

func (r *Recorder) Send(env protocol.Envelope) bool {
	r.mu.Lock()
	r.sent = append(r.sent, env)
	r.mu.Unlock()
	select {
	case r.notify <- struct{}{}:
	default:
	}
	return true
}

func (r *Recorder) JournalEvent(ctx context.Context, typ string, data any) (store.JournalEntry, error) {
	b, err := json.Marshal(data)
	if err != nil {
		return store.JournalEntry{}, err
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	e, err := r.st.AppendJournal(ctx, typ, b, time.Now().UnixMilli())
	if err != nil {
		return e, err
	}
	seq := e.Seq
	r.sent = append(r.sent, r.env(typ, nil, &seq, jsontext.Value(b), nil))
	select {
	case r.notify <- struct{}{}:
	default:
	}
	return e, nil
}

func (r *Recorder) SendChunk(runID string, env protocol.Envelope) bool { return r.Send(env) }

// SetTruncated は RunChunksTruncated が返す値を決める。
func (r *Recorder) SetTruncated(runID string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.truncated[runID] = true
}

func (r *Recorder) RunChunksTruncated(runID string) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.truncated[runID]
}

func (r *Recorder) FinishRun(runID string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.finished[runID] = true
}

// Finished は FinishRun が呼ばれたか。
func (r *Recorder) Finished(runID string) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.finished[runID]
}

func (r *Recorder) NotifyStatusChanged() {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.status++
}

// Sent は送ったものの写し。
func (r *Recorder) Sent() []protocol.Envelope {
	r.mu.Lock()
	defer r.mu.Unlock()
	return append([]protocol.Envelope(nil), r.sent...)
}

// OfType は type が typ のものだけを返す。
func (r *Recorder) OfType(typ string) []protocol.Envelope {
	var out []protocol.Envelope
	for _, e := range r.Sent() {
		if e.Type == typ {
			out = append(out, e)
		}
	}
	return out
}

// Reply は ref が id の応答を返す。
func (r *Recorder) Reply(id string) (protocol.Envelope, bool) {
	for _, e := range r.Sent() {
		if e.Ref != nil && *e.Ref == id {
			return e, true
		}
	}
	return protocol.Envelope{}, false
}

// WaitFor は cond が真になるまで待つ（最大 timeout）。
func (r *Recorder) WaitFor(t testing.TB, timeout time.Duration, cond func([]protocol.Envelope) bool) []protocol.Envelope {
	t.Helper()
	deadline := time.After(timeout)
	for {
		if s := r.Sent(); cond(s) {
			return s
		}
		select {
		case <-r.notify:
		case <-time.After(20 * time.Millisecond):
		case <-deadline:
			t.Fatalf("timed out; sent = %s", Describe(r.Sent()))
			return nil
		}
	}
}

// Describe はログ用の一覧。
func Describe(envs []protocol.Envelope) string {
	s := ""
	for _, e := range envs {
		s += fmt.Sprintf("\n  %s ref=%v err=%v data=%s", e.Type, deref(e.Ref), e.Error, e.Data)
	}
	return s
}

func deref(p *string) string {
	if p == nil {
		return "-"
	}
	return *p
}

var reqN atomic.Uint64

// Req はクライアントからのリクエストを作る。
func Req(typ string, data any) protocol.Envelope {
	b, err := json.Marshal(data)
	if err != nil {
		panic(err)
	}
	return protocol.Envelope{V: protocol.ProtocolVersion, ID: fmt.Sprintf("c-%d", reqN.Add(1)), Type: typ, Data: b}
}

// Decode は data を T に読む。
func Decode[T any](t testing.TB, env protocol.Envelope) T {
	t.Helper()
	var v T
	if err := json.Unmarshal(env.Data, &v); err != nil {
		t.Fatalf("decode %s: %v (%s)", env.Type, err, env.Data)
	}
	return v
}
