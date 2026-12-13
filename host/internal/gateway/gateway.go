// Package gateway は WebSocket の受付・Origin 検査・トークン認証・同時接続 1 台の管理と、
// 再同期（ジャーナルと実行中の chunk の続き）を行う。
//
// 仕様は docs/design/05_api.md「共通」「接続」「再接続と再同期」・01「接続」「セキュリティ」。
package gateway

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"log/slog"
	"sync"
	"sync/atomic"
	"time"

	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/host/internal/token"
	"github.com/itiwoja/remoru/internal/protocol"
)

// Path は WebSocket の待ち受けパス。
const Path = "/remoru"

// Config は gateway の設定。テストで時間と上限を短くできるようにしてある。
type Config struct {
	HostVersion string
	// conn.hello を待つ時間
	HelloTimeout time.Duration
	// ping の間隔。MaxMissedPongs 回続けて pong が来なければ切る
	PingInterval   time.Duration
	MaxMissedPongs int
	// host.status を送る間隔
	StatusInterval time.Duration
	// 1 回の書き込みの期限
	SendTimeout time.Duration
	// 受け取ったメッセージを session 側へ渡す期限
	InboundSendTimeout time.Duration
	InboundCapacity    int
	OutboundCapacity   int
	// 送信キューに入れる期限。過ぎたら接続を切る（続きは再同期で送る）
	EnqueueTimeout time.Duration
	// conn.hello を処理し終えていない接続の上限
	MaxPendingAuth int
	// 1 メッセージの上限
	MaxMessageSize int64
	// chunk の貯めの上限（実行ごと・全体）
	ChunkBufferMaxBytes   int
	ChunkBufferTotalBytes int
}

// DefaultConfig は 05 の値。
func DefaultConfig(hostVersion string) Config {
	return Config{
		HostVersion:           hostVersion,
		HelloTimeout:          10 * time.Second,
		PingInterval:          30 * time.Second,
		MaxMissedPongs:        2,
		StatusInterval:        25 * time.Second,
		SendTimeout:           10 * time.Second,
		InboundSendTimeout:    10 * time.Second,
		InboundCapacity:       256,
		OutboundCapacity:      256,
		EnqueueTimeout:        5 * time.Second,
		MaxPendingAuth:        16,
		MaxMessageSize:        13 << 20,
		ChunkBufferMaxBytes:   10 << 20,
		ChunkBufferTotalBytes: 64 << 20,
	}
}

// HostInfo は conn.welcome と host.status に載せるホストの情報を渡す。
type HostInfo interface {
	// Capabilities は使えるハーネス。
	Capabilities(ctx context.Context) []protocol.HarnessKind
	// ActiveRuns は切断中も含めて動いている実行。
	ActiveRuns(ctx context.Context) []protocol.ActiveRun
}

// NoHostInfo は使えるハーネスも実行も無い HostInfo。
type NoHostInfo struct{}

func (NoHostInfo) Capabilities(context.Context) []protocol.HarnessKind { return nil }
func (NoHostInfo) ActiveRuns(context.Context) []protocol.ActiveRun     { return nil }

// outbound は送信キューに流すもの。chunk なら runID と index が付く。
type outbound struct {
	env   protocol.Envelope
	chunk bool
	runID string
	index uint64
}

// conn は認証済みの 1 台の接続（送信口と追い出しの合図）。
type conn struct {
	id         uint64
	out        chan outbound
	superseded chan struct{} // 閉じたら追い出し
	stalled    atomic.Bool   // 送信キューが詰まって切られた
	status     chan struct{} // host.status をすぐ送る合図（容量 1）
	once       sync.Once
}

func (c *conn) supersede(stalled bool) {
	c.once.Do(func() {
		c.stalled.Store(stalled)
		close(c.superseded)
	})
}

// Gateway は gateway の共有の状態。複数の goroutine から使ってよい。
type Gateway struct {
	store   *store.Store
	tokens  token.Source
	cfg     Config
	info    HostInfo
	started time.Time
	msgSeq  atomic.Uint64
	inbound chan protocol.Envelope

	mu        sync.Mutex
	latestGen uint64
	active    *conn

	chunks chunkBuffers

	// ★ イベントの「ジャーナルに足す → 送信キューに入れる」を直列にして seq の順で届ける
	journalMu sync.Mutex
	// 認証前の接続の枠
	pendingAuth chan struct{}
}

// New は Gateway と、認証済みのクライアントから届いたメッセージ（conn.* 以外）の受け口を作る。
func New(st *store.Store, tokens token.Source, cfg Config, info HostInfo) (*Gateway, <-chan protocol.Envelope) {
	if info == nil {
		info = NoHostInfo{}
	}
	g := &Gateway{
		store:       st,
		tokens:      tokens,
		cfg:         cfg,
		info:        info,
		started:     time.Now(),
		inbound:     make(chan protocol.Envelope, max(cfg.InboundCapacity, 1)),
		pendingAuth: make(chan struct{}, max(cfg.MaxPendingAuth, 1)),
	}
	g.chunks.runs = map[string]*runChunks{}
	return g, g.inbound
}

// NextID はホストが振るメッセージ ID（h-000001 の形）。
func (g *Gateway) NextID() string {
	return fmt.Sprintf("h-%06d", g.msgSeq.Add(1))
}

// ConnectedClients は認証済みで接続しているクライアントの台数（0 か 1）。
func (g *Gateway) ConnectedClients() uint64 {
	g.mu.Lock()
	defer g.mu.Unlock()
	if g.active != nil {
		return 1
	}
	return 0
}

func (g *Gateway) activeConn() *conn {
	g.mu.Lock()
	defer g.mu.Unlock()
	return g.active
}

// register は新しい接続の世代番号を振って登録し、前の接続を追い出す。
func (g *Gateway) register() *conn {
	c := &conn{
		out:        make(chan outbound, max(g.cfg.OutboundCapacity, 1)),
		superseded: make(chan struct{}),
		status:     make(chan struct{}, 1),
	}
	g.mu.Lock()
	g.latestGen++
	c.id = g.latestGen
	prev := g.active
	g.active = c
	g.mu.Unlock()
	if prev != nil {
		prev.supersede(false)
	}
	return c
}

// unregister は自分がまだ登録されている世代のときだけ空ける。
func (g *Gateway) unregister(c *conn) {
	g.mu.Lock()
	defer g.mu.Unlock()
	if g.active == c {
		g.active = nil
	}
}

// NotifyStatusChanged は host.status をすぐ送らせる。
func (g *Gateway) NotifyStatusChanged() {
	if c := g.activeConn(); c != nil {
		select {
		case c.status <- struct{}{}:
		default:
		}
	}
}

func (g *Gateway) envelope(typ string, ref *string, seq *uint64, data any, errBody *protocol.ErrorBody) protocol.Envelope {
	env := protocol.Envelope{V: protocol.ProtocolVersion, ID: g.NextID(), Type: typ, Ref: ref, Seq: seq, Error: errBody}
	switch d := data.(type) {
	case nil:
	case jsontext.Value:
		env.Data = d
	default:
		b, err := json.Marshal(d)
		if err != nil {
			slog.Error("data を JSON にできません", "type", typ, "error", err)
		} else {
			env.Data = b
		}
	}
	return env
}

// Event は data を JSON にしてホスト発のイベントのエンベロープを作る。
func (g *Gateway) Event(typ string, data any) protocol.Envelope {
	return g.envelope(typ, nil, nil, data, nil)
}

// Response は ref に応える応答のエンベロープを作る。errBody があれば data は送らない。
func (g *Gateway) Response(req protocol.Envelope, data any, errBody *protocol.ErrorBody) protocol.Envelope {
	ref := req.ID
	if errBody != nil {
		data = nil
	}
	return g.envelope(req.Type, &ref, nil, data, errBody)
}

// Send は今のクライアントへ送る。接続が無ければ捨てて false。送信キューが詰まって
// EnqueueTimeout を過ぎたら、その接続を切って false（続きは再同期で取り戻させる）。
func (g *Gateway) Send(env protocol.Envelope) bool {
	c := g.activeConn()
	if c == nil {
		return false
	}
	return g.enqueue(c, outbound{env: env})
}

func (g *Gateway) enqueue(c *conn, m outbound) bool {
	t := time.NewTimer(g.cfg.EnqueueTimeout)
	defer t.Stop()
	select {
	case c.out <- m:
		return true
	case <-c.superseded:
		return false
	case <-t.C:
		slog.Warn("送信キューが詰まったままのため接続を切ります", "conn", c.id)
		c.supersede(true)
		return false
	}
}

// JournalEvent は ★ イベントをジャーナルに足し、今のクライアントへ seq 付きで送る。
// 接続が無ければジャーナルに足すだけで、conn.resync で送る。
func (g *Gateway) JournalEvent(ctx context.Context, typ string, data any) (store.JournalEntry, error) {
	b, err := json.Marshal(data)
	if err != nil {
		return store.JournalEntry{}, err
	}
	g.journalMu.Lock()
	defer g.journalMu.Unlock()
	e, err := g.store.AppendJournal(ctx, typ, b, time.Now().UnixMilli())
	if err != nil {
		return e, err
	}
	seq := e.Seq
	if !g.Send(g.envelope(typ, nil, &seq, jsontext.Value(b), nil)) {
		slog.Debug("クライアントへ送れなかったので ★ イベントはジャーナルにだけ残しました", "type", typ, "seq", seq)
	}
	return e, nil
}

// SendChunk は chat.chunk / shell.chunk を実行ごとの貯めに入れてから、今のクライアントへ送る。
// 接続が無ければ貯めるだけで、再同期の後に続きとして送る。送信キューが満杯なら chunk を捨てて
// 接続を切り、再接続の後の再同期で貯めから送り直させる。
func (g *Gateway) SendChunk(runID string, env protocol.Envelope) bool {
	index := g.chunks.add(runID, env, g.cfg.ChunkBufferMaxBytes, g.cfg.ChunkBufferTotalBytes)
	c := g.activeConn()
	if c == nil {
		return false
	}
	select {
	case c.out <- outbound{env: env, chunk: true, runID: runID, index: index}:
		return true
	default:
		slog.Warn("送信キューが満杯のため chunk を捨てて接続を切ります（再同期で送り直す）", "conn", c.id, "run", runID)
		c.supersede(true)
		return false
	}
}

// RunChunksTruncated は実行の chunk の貯めが上限を超えて古い分を捨てたか（chat.done / shell.exit の truncated）。
func (g *Gateway) RunChunksTruncated(runID string) bool { return g.chunks.truncated(runID) }

// FinishRun は実行の chunk の貯めを捨てる。chat.done / shell.exit をジャーナルに残したら呼ぶ。
func (g *Gateway) FinishRun(runID string) { g.chunks.remove(runID) }

func (g *Gateway) hostStatus(ctx context.Context) protocol.Envelope {
	return g.Event("host.status", protocol.HostStatus{
		UptimeSec:  uint64(time.Since(g.started).Seconds()),
		ActiveRuns: uint64(len(g.info.ActiveRuns(ctx))),
		Clients:    g.ConnectedClients(),
	})
}
