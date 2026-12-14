// Package dispatch は操作の処理（gitops・shell・filesvc・session）が共有する口：
// 応答とイベントの送り先、実行の中断、セッションごとの開始と排他、ファイル監視。
//
// ディスパッチャ本体は internal/session（#82）が持つ。ここは各パッケージが
// session に依存せずに使えるよう、共有の型だけを置く。
package dispatch

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"github.com/itiwoja/remoru/host/internal/attach"
	"log/slog"
	"sync"
	"time"

	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

// Out はクライアントへの送り口（*gateway.Gateway が満たす）。
type Out interface {
	Response(req protocol.Envelope, data any, errBody *protocol.ErrorBody) protocol.Envelope
	Event(typ string, data any) protocol.Envelope
	Send(env protocol.Envelope) bool
	JournalEvent(ctx context.Context, typ string, data any) (store.JournalEntry, error)
	SendChunk(runID string, env protocol.Envelope) bool
	RunChunksTruncated(runID string) bool
	FinishRun(runID string)
	NotifyStatusChanged()
}

// RunControl は実行（シェル・AI）を止める口。
type RunControl interface {
	// AbortSessionsAndWait は sessionIDs の実行をすべて中断し、終わるまで待つ。期限内に終われば true。
	AbortSessionsAndWait(sessionIDs []string, timeout time.Duration) bool
}

// FileWatcher は実行の前後のファイルの変化を集める口（filesvc.Watcher が満たす）。
type FileWatcher interface {
	// BeginRun は実行の前に呼ぶ。返した Run の Finish を実行の後に呼ぶ。監視できなければ nil。
	BeginRun(sessionID, worktreePath string) Run
}

// Run は 1 回の実行の監視。
type Run interface {
	// Finish は変わったファイルを file.changed（★）で 1 回送る。
	Finish(ctx context.Context, out Out)
}

// Context は処理が使う共有の口。
type Context struct {
	Store   *store.Store
	Out     Out
	Gate    *SessionGate
	Watcher FileWatcher
	// チャットに添えた画像の置き場所（ゼロ値なら画像を受け付けない）
	Attach attach.Dir

	mu       sync.Mutex
	controls []RunControl
}

// New は Context を作る。
func New(st *store.Store, out Out) *Context {
	return &Context{Store: st, Out: out, Gate: NewSessionGate()}
}

// AddRunControl は実行を止める口を足す。
func (c *Context) AddRunControl(rc RunControl) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.controls = append(c.controls, rc)
}

// AbortRunsAndWait は登録したすべての口で sessionIDs の実行を中断し、終わりを待つ。
func (c *Context) AbortRunsAndWait(sessionIDs []string, timeout time.Duration) bool {
	c.mu.Lock()
	controls := append([]RunControl(nil), c.controls...)
	c.mu.Unlock()
	if len(sessionIDs) == 0 || len(controls) == 0 {
		return true
	}
	results := make(chan bool, len(controls))
	for _, rc := range controls {
		go func() { results <- rc.AbortSessionsAndWait(sessionIDs, timeout) }()
	}
	ok := true
	for range controls {
		ok = <-results && ok
	}
	if !ok {
		slog.Warn("実行の中断が期限内に終わりませんでした", "sessions", sessionIDs, "timeout", timeout)
	}
	return ok
}

// BeginFileWatch は実行の前にワークツリーの監視を始める。監視が無ければ nil。
func (c *Context) BeginFileWatch(sessionID, worktreePath string) Run {
	if c.Watcher == nil {
		return nil
	}
	return c.Watcher.BeginRun(sessionID, worktreePath)
}

// ReplyOK は成功の応答を送る。
func (c *Context) ReplyOK(req protocol.Envelope, data any) {
	c.Out.Send(c.Out.Response(req, data, nil))
}

// ReplyEmpty は data の無い成功の応答を送る。
func (c *Context) ReplyEmpty(req protocol.Envelope) {
	c.Out.Send(c.Out.Response(req, nil, nil))
}

// ReplyError は失敗の応答を送る。details は protocol の *Details 型か nil。
func (c *Context) ReplyError(req protocol.Envelope, code protocol.ErrorCode, msg string, details any) {
	c.Out.Send(c.Out.Response(req, nil, ErrBody(code, msg, details)))
}

// ErrBody は ErrorBody を作る。
func ErrBody(code protocol.ErrorCode, msg string, details any) *protocol.ErrorBody {
	e := &protocol.ErrorBody{Code: code, Message: msg}
	if details != nil {
		e.Details = protocol.ErrorDetails(details)
	}
	return e
}

// Decode はリクエストの data を v に読む。読めなければ INVALID_PARAM で応えて false。
func (c *Context) Decode(req protocol.Envelope, v any) bool {
	data := req.Data
	if len(data) == 0 {
		data = jsontext.Value("null")
	}
	if err := json.Unmarshal(data, v); err != nil {
		c.ReplyError(req, protocol.ErrorCodeInvalidParam, req.Type+" のパラメータが不正です: "+err.Error(), nil)
		return false
	}
	return true
}

// SendEvent は ref・seq の無いイベントを送る。
func (c *Context) SendEvent(typ string, data any) {
	c.Out.Send(c.Out.Event(typ, data))
}

// SendErrorEvent はエラー付きのイベント（ref・seq 無し）を送る。
func (c *Context) SendErrorEvent(typ string, data any, errBody *protocol.ErrorBody) {
	env := c.Out.Event(typ, data)
	env.Error = errBody
	c.Out.Send(env)
}

// JournalEvent は ★ イベントをジャーナルに足して送る。失敗はログに残す。
func (c *Context) JournalEvent(ctx context.Context, typ string, data any) {
	if _, err := c.Out.JournalEvent(ctx, typ, data); err != nil {
		slog.Error("★ イベントをジャーナルに残せません", "type", typ, "error", err)
	}
}
