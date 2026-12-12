// Package session はリクエストの振り分け（ディスパッチャ）と、セッションごとの AI・シェルの取りまとめ。
//
// 03「動き方」：repo.*・tree.*（と chat.send。#82）は専用の列で 1 件ずつ順に処理し、
// git やサインインの確認を待つあいだもほかの操作を止めない。ほかはその場で処理する。
package session

import (
	"context"
	"log/slog"
	"runtime/debug"
	"strings"
	"sync"

	"github.com/itiwoja/remoru/internal/dispatch"
	"github.com/itiwoja/remoru/internal/protocol"
)

// Handler は 1 つの領域（repo.* など）のリクエストを処理する。
type Handler interface {
	Handle(ctx context.Context, req protocol.Envelope)
}

// Dispatcher は type の頭でハンドラへ振り分ける。
type Dispatcher struct {
	dc       *dispatch.Context
	serial   map[string]Handler // 順に処理する
	parallel map[string]Handler // その場で処理する
	queue    chan protocol.Envelope
	wg       sync.WaitGroup
}

// NewDispatcher は Dispatcher を作る。
func NewDispatcher(dc *dispatch.Context) *Dispatcher {
	return &Dispatcher{dc: dc, serial: map[string]Handler{}, parallel: map[string]Handler{}, queue: make(chan protocol.Envelope, 256)}
}

// Serial は prefix（"repo" など）のリクエストを専用の列で順に処理させる。
func (d *Dispatcher) Serial(prefix string, h Handler) { d.serial[prefix] = h }

// Parallel は prefix のリクエストを届いたらすぐ処理させる。
func (d *Dispatcher) Parallel(prefix string, h Handler) { d.parallel[prefix] = h }

// Run は inbound が閉じるか ctx が終わるまで振り分ける。
func (d *Dispatcher) Run(ctx context.Context, inbound <-chan protocol.Envelope) {
	d.wg.Go(func() {
		for {
			select {
			case <-ctx.Done():
				return
			case req := <-d.queue:
				d.call(ctx, d.serial[prefixOf(req.Type)], req)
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
	p := prefixOf(req.Type)
	if _, ok := d.serial[p]; ok {
		select {
		case d.queue <- req:
		case <-ctx.Done():
		}
		return
	}
	if h, ok := d.parallel[p]; ok {
		d.wg.Go(func() { d.call(ctx, h, req) })
		return
	}
	// chat.*・hist.*・harness.* などは #81・#82 で入る
	d.dc.ReplyError(req, protocol.ErrorCodeInternal, "この操作はまだ使えません", nil)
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
