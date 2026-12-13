// Package session はリクエストの振り分け（ディスパッチャ）と、セッションごとの AI の取りまとめ
// （chat.*）・履歴の読み出し（hist.*）。
//
// 03「動き方」：repo.*・tree.* と chat.send は専用の列で 1 件ずつ順に処理し、
// git やサインインの確認を待つあいだもほかの操作を止めない。ほかはその場で処理する。
package session

import (
	"context"
	"log/slog"
	"runtime/debug"
	"strings"
	"sync"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/internal/protocol"
)

// serialQueueSize は専用の列に積める件数。あふれたら INTERNAL で断る。
const serialQueueSize = 256

// Handler は 1 つの領域（repo.* など）のリクエストを処理する。
type Handler interface {
	Handle(ctx context.Context, req protocol.Envelope)
}

type queued struct {
	h   Handler
	req protocol.Envelope
}

// Dispatcher は type でハンドラへ振り分ける。完全一致の type を先に見て、なければ頭（"repo" など）で探す。
type Dispatcher struct {
	dc          *dispatch.Context
	serialTypes map[string]Handler // 順に処理する（完全一致）
	serial      map[string]Handler // 順に処理する（頭）
	parallel    map[string]Handler // その場で処理する（頭）
	queue       chan queued
	wg          sync.WaitGroup
}

// NewDispatcher は Dispatcher を作る。
func NewDispatcher(dc *dispatch.Context) *Dispatcher {
	return &Dispatcher{
		dc:          dc,
		serialTypes: map[string]Handler{},
		serial:      map[string]Handler{},
		parallel:    map[string]Handler{},
		queue:       make(chan queued, serialQueueSize),
	}
}

// Serial は prefix（"repo" など）のリクエストを専用の列で順に処理させる。
func (d *Dispatcher) Serial(prefix string, h Handler) { d.serial[prefix] = h }

// SerialType は type が typ（"chat.send" など）のリクエストを専用の列で順に処理させる。
// 同じ頭のほかの type（"chat.abort" など）は Parallel の登録に従う。
func (d *Dispatcher) SerialType(typ string, h Handler) { d.serialTypes[typ] = h }

// Parallel は prefix のリクエストを届いたらすぐ処理させる。
func (d *Dispatcher) Parallel(prefix string, h Handler) { d.parallel[prefix] = h }

// Run は inbound が閉じるか ctx が終わるまで振り分ける。
func (d *Dispatcher) Run(ctx context.Context, inbound <-chan protocol.Envelope) {
	d.wg.Go(func() {
		for {
			select {
			case <-ctx.Done():
				return
			case q := <-d.queue:
				d.call(ctx, q.h, q.req)
			}
		}
	})
	defer d.wg.Wait()
	for {
		select {
		case <-ctx.Done():
			return
		case req, ok := <-inbound:
			if !ok {
				return
			}
			d.Dispatch(ctx, req)
		}
	}
}

// Dispatch は 1 件を振り分ける。
func (d *Dispatcher) Dispatch(ctx context.Context, req protocol.Envelope) {
	h, ok := d.serialTypes[req.Type]
	if !ok {
		h, ok = d.serial[prefixOf(req.Type)]
	}
	if ok {
		// 列が詰まっても受け取りは止めない（chat.abort などを待たせない）
		select {
		case d.queue <- queued{h, req}:
		default:
			slog.Warn("直列処理の待ち行列があふれました", "type", req.Type)
			d.dc.ReplyError(req, protocol.ErrorCodeInternal, "直列処理の待ち行列があふれました", nil)
		}
		return
	}
	if h, ok := d.parallel[prefixOf(req.Type)]; ok {
		d.wg.Go(func() { d.call(ctx, h, req) })
		return
	}
	d.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "未対応のメッセージ種別です: "+req.Type, nil)
}

// call はハンドラを呼ぶ。panic しても列は止めず、INTERNAL で応える。
func (d *Dispatcher) call(ctx context.Context, h Handler, req protocol.Envelope) {
	defer func() {
		if v := recover(); v != nil {
			slog.Error("リクエストの処理中に panic しました", "type", req.Type, "panic", v, "stack", string(debug.Stack()))
			d.dc.ReplyError(req, protocol.ErrorCodeInternal, "ホストの内部エラーが発生しました", nil)
		}
	}()
	h.Handle(ctx, req)
}

func prefixOf(typ string) string {
	p, _, _ := strings.Cut(typ, ".")
	return p
}
