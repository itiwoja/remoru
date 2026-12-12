package gateway

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"log/slog"
	"net/http"
	"time"
	"unicode/utf8"

	"github.com/coder/websocket"

	"github.com/itiwoja/remoru/internal/protocol"
)

const (
	msgAuthFailed      = "認証に失敗しました"
	msgVersionMismatch = "プロトコルの版が一致しません"
	msgSuperseded      = "別の端末が接続したため切断されました"
	msgInvalidHello    = "接続メッセージの形式が不正です"
	msgInvalidResync   = "再同期メッセージの形式が不正です"
	msgSeqTooOld       = "再同期の起点がジャーナルより古いため、一覧と履歴を取り直してください"
	msgInternal        = "ホストの内部エラーが発生しました"
)

// maxTypeChars は受け取った type をホストの中で扱う最大の文字数（応答にそのまま載るので切り詰める）。
const maxTypeChars = 128

// maxLiveSeqs はライブで送った ★ イベントの seq を覚えておく上限。
const maxLiveSeqs = 4096

// maxSafeInteger は JavaScript で正確に表せる最大の整数。chunkIndex はこれ以下だけ付ける。
const maxSafeInteger = 1<<53 - 1

func errBody(code protocol.ErrorCode, msg string) *protocol.ErrorBody {
	return &protocol.ErrorBody{Code: code, Message: msg}
}

func limitType(env *protocol.Envelope) {
	if utf8.RuneCountInString(env.Type) <= maxTypeChars {
		return
	}
	n := 0
	for i := range env.Type {
		if n == maxTypeChars {
			env.Type = env.Type[:i]
			return
		}
		n++
	}
}

// ServeHTTP は /remoru の WebSocket を受け付ける。アップグレードの前に Origin を検査し（403）、
// 認証前の接続数を制限する（503）。
func (g *Gateway) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if !checkOrigin(r) {
		slog.Warn("Origin 検査で WebSocket 接続を断りました", "origin", r.Header.Get("Origin"), "host", r.Host)
		http.Error(w, "forbidden", http.StatusForbidden)
		return
	}
	select {
	case g.pendingAuth <- struct{}{}:
	default:
		slog.Warn("認証前の接続数が上限に達したため WebSocket 接続を断りました")
		http.Error(w, "busy", http.StatusServiceUnavailable)
		return
	}
	released := false
	release := func() {
		if !released {
			released = true
			<-g.pendingAuth
		}
	}
	defer release()
	// Origin は上で自分で検査した（スキームの違いを許すため）ので、ライブラリの検査は使わない
	ws, err := websocket.Accept(w, r, &websocket.AcceptOptions{InsecureSkipVerify: true})
	if err != nil {
		return
	}
	defer ws.CloseNow()
	ws.SetReadLimit(g.cfg.MaxMessageSize)
	g.handle(r.Context(), ws, release)
}

func (g *Gateway) write(ctx context.Context, ws *websocket.Conn, env protocol.Envelope) error {
	b, err := json.Marshal(env)
	if err != nil {
		return err
	}
	wctx, cancel := context.WithTimeout(ctx, g.cfg.SendTimeout)
	defer cancel()
	return ws.Write(wctx, websocket.MessageText, b)
}

// denyAndClose は conn.deny を送って閉じる。
func (g *Gateway) denyAndClose(ctx context.Context, ws *websocket.Conn, ref *string, code protocol.ErrorCode, msg string) {
	if err := g.write(ctx, ws, g.envelope("conn.deny", ref, nil, nil, errBody(code, msg))); err == nil {
		ws.Close(websocket.StatusPolicyViolation, "")
	}
}

// waitHello は conn.hello を待って版とトークンを確かめ、通れば接続を登録する。
func (g *Gateway) waitHello(ctx context.Context, ws *websocket.Conn) (*conn, string, bool) {
	hctx, cancel := context.WithTimeout(ctx, g.cfg.HelloTimeout)
	defer cancel()
	for {
		typ, data, err := ws.Read(hctx)
		if err != nil {
			if hctx.Err() != nil && ctx.Err() == nil {
				slog.Debug("conn.hello が届かないため切断します")
				ws.Close(websocket.StatusPolicyViolation, "")
			}
			return nil, "", false
		}
		if typ != websocket.MessageText {
			continue
		}
		var env protocol.Envelope
		if json.Unmarshal(data, &env) != nil || env.Type != "conn.hello" {
			continue // conn.hello より前のメッセージは捨てる
		}
		ref := env.ID
		if env.V != protocol.ProtocolVersion {
			slog.Warn("プロトコルの版が一致しないため接続を断りました", "v", env.V)
			g.denyAndClose(ctx, ws, &ref, protocol.ErrorCodeProtocolVersionMismatch, msgVersionMismatch)
			return nil, "", false
		}
		var hello protocol.ConnHello
		if json.Unmarshal(env.Data, &hello) != nil || !validClientOs(hello.ClientOs) {
			slog.Warn("conn.hello の data が不正なため接続を断りました")
			g.denyAndClose(ctx, ws, &ref, protocol.ErrorCodeInvalidParam, msgInvalidHello)
			return nil, "", false
		}
		if !g.tokens.Verify(hello.Token) {
			slog.Warn("ペアリングトークンが一致しないため接続を断りました", "clientOs", hello.ClientOs, "clientVersion", hello.ClientVersion)
			g.denyAndClose(ctx, ws, &ref, protocol.ErrorCodeAuthFailed, msgAuthFailed)
			return nil, "", false
		}
		c := g.register()
		slog.Info("クライアント接続を認証しました", "conn", c.id, "clientOs", hello.ClientOs, "clientVersion", hello.ClientVersion)
		return c, ref, true
	}
}

func validClientOs(o protocol.ClientOs) bool {
	switch o {
	case protocol.ClientOsWindows, protocol.ClientOsLinux, protocol.ClientOsWeb:
		return true
	}
	return false
}

// session は認証済みの 1 本の接続の、送信側の状態（再送とライブ送信の重複を捨てるため）。
type session struct {
	g  *Gateway
	ws *websocket.Conn
	c  *conn
	// ライブで送った seq。再同期の再送ではここにあるものだけを除く
	live map[uint64]struct{}
	// 再同期で送り終えた範囲の上端。これ以下のライブ送信は捨てる
	replayMark uint64
	// 実行ごとの、この接続へ送った chunk の通し番号
	chunkMark map[string]uint64
}

func (g *Gateway) handle(ctx context.Context, ws *websocket.Conn, releasePending func()) {
	c, helloID, ok := g.waitHello(ctx, ws)
	releasePending()
	if !ok {
		return
	}
	defer func() {
		g.unregister(c)
		slog.Info("クライアント接続を終了しました", "conn", c.id)
	}()
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()

	// conn.welcome（情報を取るのも書き込みの期限の中で行う）
	wctx, wcancel := context.WithTimeout(ctx, g.cfg.SendTimeout)
	cur, err := g.store.CurrentJournalSeq(wctx)
	welcome := protocol.ConnWelcome{
		HostVersion:  g.cfg.HostVersion,
		CurrentSeq:   cur,
		Capabilities: g.info.Capabilities(wctx),
		ActiveRuns:   g.info.ActiveRuns(wctx),
	}
	wcancel()
	if err != nil {
		slog.Error("ジャーナルの最新の seq を読めません", "error", err)
		g.denyAndClose(ctx, ws, &helloID, protocol.ErrorCodeInternal, msgInternal)
		return
	}
	if isClosed(c.superseded) {
		g.closeSuperseded(ctx, ws, c)
		return
	}
	if g.write(ctx, ws, g.envelope("conn.welcome", &helloID, nil, welcome, nil)) != nil {
		return
	}
	if g.write(ctx, ws, g.hostStatus(ctx)) != nil {
		return
	}

	s := &session{g: g, ws: ws, c: c, live: map[uint64]struct{}{}, chunkMark: map[string]uint64{}}
	resyncs := make(chan protocol.Envelope)
	stall := make(chan struct{})
	readDone := make(chan struct{})
	go func() {
		defer close(readDone)
		g.readLoop(ctx, ws, resyncs, stall)
	}()

	pongs := make(chan error, 1)
	ping := time.NewTicker(g.cfg.PingInterval)
	defer ping.Stop()
	status := time.NewTicker(g.cfg.StatusInterval)
	defer status.Stop()
	missed, pinging := 0, false

	for {
		select {
		case <-c.superseded:
			g.closeSuperseded(ctx, ws, c)
			return
		case <-readDone:
			return
		case <-stall:
			slog.Warn("session へ渡す待ちが上限を超えたため切断します", "conn", c.id)
			g.denyAndClose(ctx, ws, nil, protocol.ErrorCodeInternal, msgInternal)
			return
		case req := <-resyncs:
			if err := s.resync(ctx, req); err != nil {
				slog.Warn("conn.resync の途中で送信に失敗したため切断します", "conn", c.id, "error", err)
				return
			}
		case m := <-c.out:
			env, ok := s.classify(m)
			if !ok {
				continue
			}
			if err := g.write(ctx, ws, env); err != nil {
				slog.Warn("送信に失敗したため切断します", "conn", c.id, "type", env.Type, "error", err)
				return
			}
		case <-ping.C:
			if pinging {
				continue
			}
			pinging = true
			go func() {
				pctx, cancel := context.WithTimeout(ctx, g.cfg.PingInterval)
				defer cancel()
				pongs <- ws.Ping(pctx)
			}()
		case err := <-pongs:
			pinging = false
			if err == nil {
				missed = 0
				continue
			}
			if ctx.Err() != nil {
				return
			}
			missed++
			if missed >= max(g.cfg.MaxMissedPongs, 1) {
				slog.Warn("pong が続けて返らないため切断します", "conn", c.id, "missed", missed)
				ws.CloseNow()
				return
			}
		case <-c.status:
			if g.write(ctx, ws, g.hostStatus(ctx)) != nil {
				return
			}
			status.Reset(g.cfg.StatusInterval)
		case <-status.C:
			if g.write(ctx, ws, g.hostStatus(ctx)) != nil {
				return
			}
		}
	}
}

func isClosed(ch <-chan struct{}) bool {
	select {
	case <-ch:
		return true
	default:
		return false
	}
}

func (g *Gateway) closeSuperseded(ctx context.Context, ws *websocket.Conn, c *conn) {
	if c.stalled.Load() {
		slog.Warn("送信キューが詰まったため接続を切ります", "conn", c.id)
		ws.CloseNow()
		return
	}
	slog.Info("別の端末が接続したため切断します", "conn", c.id)
	g.denyAndClose(ctx, ws, nil, protocol.ErrorCodeSuperseded, msgSuperseded)
}

// readLoop は受け取ったメッセージを振り分ける。conn.resync は送信側へ、それ以外は session 側へ渡す。
func (g *Gateway) readLoop(ctx context.Context, ws *websocket.Conn, resyncs chan<- protocol.Envelope, stall chan<- struct{}) {
	for {
		typ, data, err := ws.Read(ctx)
		if err != nil {
			return
		}
		if typ != websocket.MessageText {
			continue
		}
		var env protocol.Envelope
		if json.Unmarshal(data, &env) != nil {
			slog.Debug("不正な JSON を受け取ったので捨てました")
			continue
		}
		limitType(&env)
		switch env.Type {
		case "conn.hello":
			continue // 認証後の重複は捨てる
		case "conn.resync":
			select {
			case resyncs <- env:
			case <-ctx.Done():
				return
			}
			continue
		}
		t := time.NewTimer(g.cfg.InboundSendTimeout)
		select {
		case g.inbound <- env:
			t.Stop()
		case <-ctx.Done():
			t.Stop()
			return
		case <-t.C:
			close(stall)
			return
		}
	}
}

// classify は送信キューから出したものを、この接続の重複の記録と突き合わせる。
func (s *session) classify(m outbound) (protocol.Envelope, bool) {
	if m.chunk {
		if mark, ok := s.chunkMark[m.runID]; ok && m.index <= mark {
			return protocol.Envelope{}, false // 再送済み
		}
		s.chunkMark[m.runID] = m.index
		return withChunkIndex(m.env, m.index), true
	}
	env := m.env
	if env.Seq != nil {
		if *env.Seq <= s.replayMark {
			return protocol.Envelope{}, false // 再送済み
		}
		s.recordLive(*env.Seq)
	}
	if id, ok := runEndID(env); ok {
		s.g.chunks.remove(id)
		delete(s.chunkMark, id)
	}
	return env, true
}

func (s *session) recordLive(seq uint64) {
	s.live[seq] = struct{}{}
	if len(s.live) <= maxLiveSeqs {
		return
	}
	minSeq := seq
	for k := range s.live {
		minSeq = min(minSeq, k)
	}
	delete(s.live, minSeq)
}

// resync は conn.resync を処理する：ジャーナルの掃除 → 抜けていたイベントを元の type・seq のまま送る
// → 完了の応答 → 実行中の chunk の続きを送る。
func (s *session) resync(ctx context.Context, req protocol.Envelope) error {
	g := s.g
	ref := req.ID
	respond := func(e *protocol.ErrorBody) error {
		return g.write(ctx, s.ws, g.envelope("conn.resync", &ref, nil, nil, e))
	}
	if _, err := g.store.PruneJournal(ctx, time.Now().UnixMilli()); err != nil {
		slog.Warn("ジャーナルの掃除に失敗しました", "error", err)
	}
	var body protocol.ConnResync
	if len(req.Data) == 0 || json.Unmarshal(req.Data, &body) != nil {
		return respond(errBody(protocol.ErrorCodeInvalidParam, msgInvalidResync))
	}
	r, err := g.store.ResyncJournal(ctx, body.LastSeq)
	if err != nil {
		slog.Error("再同期のジャーナルを読めません", "error", err)
		return respond(errBody(protocol.ErrorCodeInternal, msgInternal))
	}
	if r.TooOld {
		slog.Info("再同期の起点が古いため SEQ_TOO_OLD を返します", "lastSeq", body.LastSeq, "current", r.CurrentSeq)
		return respond(errBody(protocol.ErrorCodeSeqTooOld, msgSeqTooOld))
	}
	finished := map[string]bool{}
	for _, e := range r.Events {
		if _, sent := s.live[e.Seq]; sent {
			continue
		}
		seq := e.Seq
		env := g.envelope(e.Type, nil, &seq, e.Data, nil)
		if err := g.write(ctx, s.ws, env); err != nil {
			return err
		}
		if id, ok := runEndID(env); ok {
			finished[id] = true
		}
	}
	if n := len(r.Events); n > 0 {
		s.replayMark = max(s.replayMark, r.Events[n-1].Seq)
		for k := range s.live {
			if k <= s.replayMark {
				delete(s.live, k)
			}
		}
	}
	if err := respond(nil); err != nil {
		return err
	}
	for id := range finished {
		g.chunks.remove(id)
		delete(s.chunkMark, id)
	}
	for _, run := range g.chunks.snapshot() {
		if finished[run.runID] || len(run.entries) == 0 {
			continue
		}
		for _, e := range run.entries {
			if err := g.write(ctx, s.ws, withChunkIndex(e.env, e.index)); err != nil {
				return err
			}
		}
		s.chunkMark[run.runID] = run.entries[len(run.entries)-1].index
	}
	return nil
}

// withChunkIndex は data に chunkIndex を入れたエンベロープを返す（JavaScript で表せる範囲だけ）。
func withChunkIndex(env protocol.Envelope, index uint64) protocol.Envelope {
	var obj map[string]jsontext.Value
	if json.Unmarshal(env.Data, &obj) != nil || obj == nil {
		return env
	}
	delete(obj, "chunkIndex")
	if index <= maxSafeInteger {
		b, _ := json.Marshal(index)
		obj["chunkIndex"] = b
	}
	b, err := json.Marshal(obj, json.Deterministic(true))
	if err != nil {
		return env
	}
	env.Data = b
	return env
}

// runEndID は chat.done / shell.exit の data から runId を取り出す。
func runEndID(env protocol.Envelope) (string, bool) {
	if env.Type != "chat.done" && env.Type != "shell.exit" {
		return "", false
	}
	var d struct {
		RunID string `json:"runId"`
	}
	if json.Unmarshal(env.Data, &d) != nil || d.RunID == "" {
		return "", false
	}
	return d.RunID, true
}
