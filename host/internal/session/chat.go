package session

import (
	"context"
	"errors"
	"log/slog"
	"os"
	"strings"
	"sync"
	"time"

	"github.com/itiwoja/remoru/host/internal/attach"
	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/host/internal/id"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

const (
	// textFlushInterval ごとに、続けて届いた本文を 1 つのパートにまとめて保存する（03「動き方」）。
	textFlushInterval = 500 * time.Millisecond
	// rewindAbortTimeout は巻き戻しの前に、セッションの実行（AI・シェル）が止まるのを待つ上限。
	rewindAbortTimeout = 10 * time.Second
	// doneWait は Events が閉じたあと、結果（Done）を待つ上限。
	doneWait = 5 * time.Second
)

// Harnesses は種類からハーネスを探す口（*harness.Service が満たす）。
type Harnesses interface {
	Get(kind protocol.HarnessKind) harness.Harness
}

// chatRun は動いているチャット 1 件。フィールドは Chat.mu で守る。
type chatRun struct {
	sessionID string
	// Start が返るまでは nil
	run            *harness.Run
	abortRequested bool
	// chat.done と file.changed を送り終えたら閉じる
	done chan struct{}
}

// Chat は chat.send / chat.compact / chat.abort を処理する。dispatch.RunControl を満たす。
type Chat struct {
	dc        *dispatch.Context
	harnesses Harnesses

	mu   sync.Mutex
	runs map[string]*chatRun

	// rewindAbortTimeout は巻き戻しの前の中断を待つ上限（テストで短くする）。
	rewindAbortTimeout time.Duration
}

// NewChat は Chat を作り、実行を止める口として dc に登録する。
func NewChat(dc *dispatch.Context, harnesses Harnesses) *Chat {
	c := &Chat{dc: dc, harnesses: harnesses, runs: map[string]*chatRun{}, rewindAbortTimeout: rewindAbortTimeout}
	dc.AddRunControl(c)
	return c
}

// ActiveRuns は動いているチャットの一覧（conn.welcome・host.status 用）。
func (c *Chat) ActiveRuns() []protocol.ActiveRun {
	c.mu.Lock()
	defer c.mu.Unlock()
	out := make([]protocol.ActiveRun, 0, len(c.runs))
	for runID, r := range c.runs {
		out = append(out, protocol.ActiveRun{RunID: runID, SessionID: r.sessionID, Kind: protocol.RunKindChat})
	}
	return out
}

// AbortSessionsAndWait は sessionIDs のチャットをすべて中断し、chat.done の記録まで待つ。
func (c *Chat) AbortSessionsAndWait(sessionIDs []string, timeout time.Duration) bool {
	want := map[string]bool{}
	for _, s := range sessionIDs {
		want[s] = true
	}
	var waits []chan struct{}
	c.mu.Lock()
	for _, r := range c.runs {
		if want[r.sessionID] {
			r.abortRequested = true
			if r.run != nil {
				r.run.Abort()
			}
			waits = append(waits, r.done)
		}
	}
	c.mu.Unlock()
	deadline := time.NewTimer(timeout)
	defer deadline.Stop()
	for _, w := range waits {
		select {
		case <-w:
		case <-deadline.C:
			slog.Warn("チャットの中断が期限内に終わりませんでした", "sessions", sessionIDs, "timeout", timeout)
			return false
		}
	}
	return true
}

// Handle は chat.* を処理する。
func (c *Chat) Handle(ctx context.Context, req protocol.Envelope) {
	switch req.Type {
	case "chat.send":
		c.send(ctx, req)
	case "chat.new":
		c.newConversation(ctx, req)
	case "chat.resume":
		c.resume(ctx, req)
	case "chat.compact":
		c.compact(ctx, req)
	case "chat.abort":
		c.abort(req)
	default:
		c.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "未対応のメッセージ種別です: "+req.Type, nil)
	}
}

func (c *Chat) abort(req protocol.Envelope) {
	var p protocol.ChatAbort
	if !c.dc.Decode(req, &p) {
		return
	}
	c.mu.Lock()
	if r, ok := c.runs[p.RunID]; ok {
		r.abortRequested = true
		if r.run != nil {
			r.run.Abort()
		}
	}
	c.mu.Unlock()
	// 終わっている・知らない runId でも成功を返す
	c.dc.ReplyEmpty(req)
}

// newConversation は現在のスレッドの履歴とハーネス会話を初期化する。
func (c *Chat) newConversation(ctx context.Context, req protocol.Envelope) {
	var p protocol.ChatNew
	if !c.dc.Decode(req, &p) {
		return
	}
	sess, ok := c.session(ctx, req, p.SessionID)
	if !ok {
		return
	}
	release := c.dc.Gate.Exclusive(sess.ID, c.rewindAbortTimeout)
	if release == nil {
		c.dc.ReplyError(req, protocol.ErrorCodeInternal, "実行開始処理の完了待ちがタイムアウトしたため新しい会話を始められませんでした", nil)
		return
	}
	defer release()
	if !c.dc.AbortRunsAndWait([]string{sess.ID}, c.rewindAbortTimeout) {
		c.dc.ReplyError(req, protocol.ErrorCodeInternal, "実行中タスクの中断が期限内に終わらなかったため新しい会話を始められませんでした", nil)
		return
	}
	if err := c.dc.Store.ClearConversation(ctx, sess.ID); err != nil {
		c.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
		return
	}
	c.dc.ReplyEmpty(req)
}

// resume はワークツリーの最新のハーネス会話を次の送信から再開する。
func (c *Chat) resume(ctx context.Context, req protocol.Envelope) {
	var p protocol.ChatResume
	if !c.dc.Decode(req, &p) {
		return
	}
	sess, ok := c.session(ctx, req, p.SessionID)
	if !ok {
		return
	}
	h := c.harnesses.Get(p.Harness)
	if h == nil {
		c.dc.ReplyError(req, protocol.ErrorCodeHarnessUnavailable, "指定されたハーネスは利用できません", nil)
		return
	}
	if c.hasRun(sess.ID) {
		c.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "このスレッドでは AI が実行中です", nil)
		return
	}
	release := c.dc.Gate.TryStart(sess.ID)
	if release == nil {
		c.dc.ReplyError(req, protocol.ErrorCodeInternal, "このセッションは履歴を変更中のため会話を再開できません", nil)
		return
	}
	defer release()
	sid, err := h.Resume(ctx, sess.WorktreePath)
	if err != nil {
		he := harness.AsError(err)
		c.dc.ReplyError(req, he.Code(), he.Error(), nil)
		return
	}
	updated, err := c.dc.Store.SetHarnessSessionIfGeneration(ctx, sess.ID, p.Harness, sid, sess.RewindGeneration)
	if err != nil {
		c.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
		return
	}
	if !updated {
		c.dc.ReplyError(req, protocol.ErrorCodeInternal, "会話の世代が変わったため再開できませんでした", nil)
		return
	}
	c.dc.ReplyEmpty(req)
}

// send は履歴に user と running の assistant を足してから応え、実行を別の goroutine で進める。
func (c *Chat) send(ctx context.Context, req protocol.Envelope) {
	var p protocol.ChatSend
	if !c.dc.Decode(req, &p) {
		return
	}
	if strings.TrimSpace(p.Text) == "" && len(p.Images) == 0 {
		c.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "送信する本文が空です", nil)
		return
	}
	if strings.TrimSpace(p.Model) == "" {
		c.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "使用するモデルが空です", nil)
		return
	}
	if p.RewindFromSeq != nil && *p.RewindFromSeq == 0 {
		c.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "巻き戻し先の連番は 1 以上を指定してください", nil)
		return
	}
	sess, ok := c.session(ctx, req, p.SessionID)
	if !ok {
		return
	}
	if fi, err := os.Stat(sess.WorktreePath); err != nil || !fi.IsDir() {
		c.dc.ReplyError(req, protocol.ErrorCodeNotFound, "ワークツリーのディレクトリが存在しません", nil)
		return
	}
	h := c.harnesses.Get(p.Harness)
	if h == nil {
		c.dc.ReplyError(req, protocol.ErrorCodeHarnessUnavailable, "指定されたハーネスは利用できません", nil)
		return
	}
	// 画像はファイルにして、本文の後ろにパスの行を足す（履歴にもこのまま残す）
	paths, err := c.dc.Attach.Save(sess.ID, p.Images)
	if errors.Is(err, attach.ErrInvalid) {
		c.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, err.Error(), nil)
		return
	} else if err != nil {
		c.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
		return
	}
	started := false
	defer func() {
		if !started {
			for _, path := range paths {
				_ = os.Remove(path)
			}
		}
	}()
	text := attach.Prompt(p.Text, paths)
	harnessKind := p.Harness
	model := p.Model
	newMsg := func(role protocol.HistRole, content string, status protocol.HistStatus) store.NewMessage {
		return store.NewMessage{
			Role: role, Kind: protocol.HistKindChat, Content: content,
			Harness: &harnessKind, Model: &model, Effort: p.Effort,
			Status: status, CreatedAt: time.Now().UnixMilli(),
		}
	}
	user := newMsg(protocol.HistRoleUser, text, protocol.HistStatusComplete)
	assistant := newMsg(protocol.HistRoleAssistant, "", protocol.HistStatusRunning)

	var (
		harnessSessionID string
		fresh            bool
		assistantSeq     uint64
		generation       uint64
	)
	if p.RewindFromSeq != nil {
		res, release, ok := c.rewind(ctx, req, sess, *p.RewindFromSeq, user, assistant)
		if !ok {
			return
		}
		// 実行中の一覧に載せ終えるまで排他を持つ
		defer release()
		fresh, assistantSeq, generation = true, res.Assistant.Seq, res.RewindGeneration
	} else {
		// 巻き戻し・削除の最中なら断る。取った枠は実行中の一覧に載せ終えるまで持つ
		release := c.dc.Gate.TryStart(sess.ID)
		if release == nil {
			c.dc.ReplyError(req, protocol.ErrorCodeInternal, "このセッションは巻き戻し中のためチャットを送信できません", nil)
			return
		}
		defer release()
		// 枠を取ってから会話 ID と世代を読み直す（直前の巻き戻しを反映する）
		cur, ok := c.session(ctx, req, sess.ID)
		if !ok {
			return
		}
		harnessSessionID = cur.HarnessSessions[harnessKind]
		fresh, generation = harnessSessionID == "", cur.RewindGeneration
		u, err := c.dc.Store.AppendMessage(ctx, sess.ID, user)
		if err != nil {
			c.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
			return
		}
		a, err := c.dc.Store.AppendMessage(ctx, sess.ID, assistant)
		if err != nil {
			slog.Warn("assistant のメッセージを足せません（先に足した user は残ります）", "session", sess.ID, "userSeq", u.Seq, "error", err)
			c.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
			return
		}
		assistantSeq = a.Seq
	}

	var effort string
	if p.Effort != nil {
		effort = *p.Effort
	}
	runReq := harness.RunRequest{Cwd: sess.WorktreePath, Model: p.Model, Effort: effort, Text: text, SessionID: harnessSessionID}
	runID := id.New()
	entry := &chatRun{sessionID: sess.ID, done: make(chan struct{})}
	c.mu.Lock()
	c.runs[runID] = entry
	c.mu.Unlock()
	started = true
	c.dc.Out.NotifyStatusChanged()
	c.dc.ReplyOK(req, protocol.ChatSendResponse{RunID: runID, HarnessContextFresh: fresh})

	t := &chatTask{
		c: c, h: h, kind: harnessKind, sessionID: sess.ID, runID: runID,
		seq: assistantSeq, generation: generation, req: runReq, entry: entry,
		watch: c.dc.BeginFileWatch(sess.ID, sess.WorktreePath),
	}
	go t.run(context.WithoutCancel(ctx))
}

// compact は running の compact を履歴に足してから応え、会話の要約を別の goroutine で進める（01「会話の要約」）。
func (c *Chat) compact(ctx context.Context, req protocol.Envelope) {
	var p protocol.ChatCompact
	if !c.dc.Decode(req, &p) {
		return
	}
	if strings.TrimSpace(p.Model) == "" {
		c.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "使用するモデルが空です", nil)
		return
	}
	sess, ok := c.session(ctx, req, p.SessionID)
	if !ok {
		return
	}
	if fi, err := os.Stat(sess.WorktreePath); err != nil || !fi.IsDir() {
		c.dc.ReplyError(req, protocol.ErrorCodeNotFound, "ワークツリーのディレクトリが存在しません", nil)
		return
	}
	h := c.harnesses.Get(p.Harness)
	if h == nil {
		c.dc.ReplyError(req, protocol.ErrorCodeHarnessUnavailable, "指定されたハーネスは利用できません", nil)
		return
	}
	release := c.dc.Gate.TryStart(sess.ID)
	if release == nil {
		c.dc.ReplyError(req, protocol.ErrorCodeInternal, "このセッションは巻き戻し中のため要約できません", nil)
		return
	}
	defer release()
	cur, ok := c.session(ctx, req, sess.ID)
	if !ok {
		return
	}
	harnessSessionID := cur.HarnessSessions[p.Harness]
	if harnessSessionID == "" {
		c.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "このスレッドにはまだ要約する会話がありません", nil)
		return
	}
	if c.hasRun(sess.ID) {
		c.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "このスレッドでは AI が実行中です", nil)
		return
	}
	harnessKind, model := p.Harness, p.Model
	var instructions string
	if p.Instructions != nil {
		instructions = strings.TrimSpace(*p.Instructions)
	}
	a, err := c.dc.Store.AppendMessage(ctx, sess.ID, store.NewMessage{
		Role: protocol.HistRoleAssistant, Kind: protocol.HistKindCompact, Content: instructions,
		Harness: &harnessKind, Model: &model, Effort: p.Effort,
		Status: protocol.HistStatusRunning, CreatedAt: time.Now().UnixMilli(),
	})
	if err != nil {
		c.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
		return
	}
	var effort string
	if p.Effort != nil {
		effort = *p.Effort
	}
	runReq := harness.RunRequest{
		Cwd: sess.WorktreePath, Model: p.Model, Effort: effort, SessionID: harnessSessionID,
		Compact: true, Instructions: instructions,
	}
	runID := id.New()
	entry := &chatRun{sessionID: sess.ID, done: make(chan struct{})}
	c.mu.Lock()
	c.runs[runID] = entry
	c.mu.Unlock()
	c.dc.Out.NotifyStatusChanged()
	c.dc.ReplyOK(req, protocol.ChatCompactResponse{RunID: runID})

	// 要約はファイルを変えないので、ファイルの変化は見ない
	t := &chatTask{
		c: c, h: h, kind: harnessKind, sessionID: sess.ID, runID: runID,
		seq: a.Seq, generation: cur.RewindGeneration, req: runReq, entry: entry,
	}
	go t.run(context.WithoutCancel(ctx))
}

// hasRun はそのセッションでチャット（要約を含む）が動いているか。
func (c *Chat) hasRun(sessionID string) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	for _, r := range c.runs {
		if r.sessionID == sessionID {
			return true
		}
	}
	return false
}

// session はセッションを読む。無ければ NOT_FOUND で応えて false。
func (c *Chat) session(ctx context.Context, req protocol.Envelope, sessionID string) (store.Session, bool) {
	sess, err := c.dc.Store.GetSession(ctx, sessionID)
	if errors.Is(err, store.ErrNotFound) {
		c.dc.ReplyError(req, protocol.ErrorCodeNotFound, "指定されたセッションが見つかりません", nil)
		return store.Session{}, false
	} else if err != nil {
		c.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
		return store.Session{}, false
	}
	return sess, true
}

// rewind は fromSeq 以降を消して user・assistant を足す。セッションの実行をすべて止めたことを
// 確かめてからでないと消さない。成功したら排他を持ったまま返す（呼び手が release する）。
func (c *Chat) rewind(ctx context.Context, req protocol.Envelope, sess store.Session, fromSeq uint64, user, assistant store.NewMessage) (store.RewindResult, func(), bool) {
	// 先に、巻き戻し先がこのセッションの自分のチャット発言かを確かめる（違えば何も止めない）
	target, err := c.dc.Store.GetMessage(ctx, sess.ID, fromSeq)
	switch {
	case errors.Is(err, store.ErrNotFound):
		c.dc.ReplyError(req, protocol.ErrorCodeNotFound, "巻き戻し対象のメッセージが見つかりません", nil)
		return store.RewindResult{}, nil, false
	case err != nil:
		c.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
		return store.RewindResult{}, nil, false
	case target.Role != protocol.HistRoleUser || target.Kind != protocol.HistKindChat:
		c.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "自分のチャット発言以外は編集・再送信できません", nil)
		return store.RewindResult{}, nil, false
	}

	timeout := c.rewindAbortTimeout
	deadline := time.Now().Add(timeout)
	// 開始の途中の実行が一覧に載るのを待ち、巻き戻しの間は新しい実行を始めさせない
	release := c.dc.Gate.Exclusive(sess.ID, timeout)
	if release == nil {
		c.dc.ReplyError(req, protocol.ErrorCodeInternal, "実行開始処理の完了待ちがタイムアウトしたため巻き戻せませんでした", nil)
		return store.RewindResult{}, nil, false
	}
	if !c.dc.AbortRunsAndWait([]string{sess.ID}, max(time.Until(deadline), 0)) {
		release()
		c.dc.ReplyError(req, protocol.ErrorCodeInternal, "実行中タスクの中断が期限内に終わらなかったため巻き戻せませんでした", nil)
		return store.RewindResult{}, nil, false
	}
	res, err := c.dc.Store.RewindAndAppendChat(ctx, sess.ID, fromSeq, user, assistant)
	if err != nil {
		release()
		switch {
		case errors.Is(err, store.ErrNotFound):
			c.dc.ReplyError(req, protocol.ErrorCodeNotFound, "巻き戻し対象のメッセージが見つかりません", nil)
		case errors.Is(err, store.ErrInvalid):
			c.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "巻き戻し先の連番が不正です", nil)
		default:
			c.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
		}
		return store.RewindResult{}, nil, false
	}
	return res, release, true
}

// chatTask は 1 回のチャットの実行。
type chatTask struct {
	c          *Chat
	h          harness.Harness
	kind       protocol.HarnessKind
	sessionID  string
	runID      string
	seq        uint64 // assistant のメッセージ
	generation uint64 // 送ったときの巻き戻しの世代
	req        harness.RunRequest
	entry      *chatRun
	watch      dispatch.Run

	pending strings.Builder // まだ保存していない本文
}

func (t *chatTask) run(ctx context.Context) {
	// chat.done・file.changed を送り、chunk の貯めを捨ててから待ち手に知らせる
	defer close(t.entry.done)
	defer t.c.dc.Out.FinishRun(t.runID)

	d := t.stream(ctx)
	t.flush(ctx)
	if _, err := t.c.dc.Store.UpdateMessageStatus(ctx, t.sessionID, t.seq, histStatus(d.Status), nil); err != nil {
		slog.Warn("チャットのメッセージの状態を更新できません", "session", t.sessionID, "seq", t.seq, "error", err)
	}
	t.c.dc.JournalEvent(ctx, "chat.done", protocol.ChatDone{
		SessionID: t.sessionID, RunID: t.runID, Status: d.Status, Error: d.Error, Usage: d.Usage,
		Truncated: t.c.dc.Out.RunChunksTruncated(t.runID),
	})
	// 状態の更新と chat.done の記録を終えてから一覧から外す（記録の途中で中断の対象から漏らさない）
	t.c.mu.Lock()
	delete(t.c.runs, t.runID)
	t.c.mu.Unlock()
	t.c.dc.Out.NotifyStatusChanged()
	if t.watch != nil {
		t.watch.Finish(ctx, t.c.dc.Out)
	}
}

// stream はハーネスを動かし、届いたものを送って保存する。結果を返す。
func (t *chatTask) stream(ctx context.Context) harness.Done {
	run, err := t.h.Start(t.req)
	if err != nil {
		he := harness.AsError(err)
		return harness.Done{Status: protocol.ChatStatusFailed, Error: &protocol.ErrorBody{Code: he.Code(), Message: he.Error()}}
	}
	t.c.mu.Lock()
	t.entry.run = run
	aborted := t.entry.abortRequested
	t.c.mu.Unlock()
	if aborted {
		run.Abort()
	}

	var flushTimer *time.Timer
	var flushC <-chan time.Time
	defer func() {
		if flushTimer != nil {
			flushTimer.Stop()
		}
	}()
	flushNow := func() {
		if flushTimer != nil {
			flushTimer.Stop()
			flushTimer, flushC = nil, nil
		}
		t.flush(ctx)
	}
	for {
		select {
		case <-flushC:
			flushTimer, flushC = nil, nil
			t.flush(ctx)
		case ev, ok := <-run.Events:
			if !ok {
				return t.result(run)
			}
			switch {
			case ev.Part != nil:
				part := *ev.Part
				// 先に送り、そのあと保存する
				out := t.c.dc.Out
				out.SendChunk(t.runID, out.Event("chat.chunk", protocol.ChatChunk{SessionID: t.sessionID, RunID: t.runID, Part: part}))
				switch part.Kind {
				case protocol.PartKindText:
					if part.Text != "" {
						t.pending.WriteString(part.Text)
						if flushTimer == nil {
							flushTimer = time.NewTimer(textFlushInterval)
							flushC = flushTimer.C
						}
					}
				case protocol.PartKindTool:
					flushNow()
					t.upsertTool(ctx, part)
				default:
					flushNow()
					t.appendPart(ctx, part)
				}
			case ev.SessionID != "":
				ok, err := t.c.dc.Store.SetHarnessSessionIfGeneration(ctx, t.sessionID, t.kind, ev.SessionID, t.generation)
				if err != nil {
					slog.Warn("ハーネスの会話 ID を保存できません", "session", t.sessionID, "harness", t.kind, "error", err)
				} else if !ok {
					slog.Debug("巻き戻した前の実行の会話 ID は保存しません", "session", t.sessionID, "run", t.runID, "generation", t.generation)
				}
			}
		}
	}
}

// result は Events が閉じたあとの結果。届かなければ失敗にする。
func (t *chatTask) result(run *harness.Run) harness.Done {
	select {
	case d, ok := <-run.Done:
		if ok {
			return d
		}
	case <-time.After(doneWait):
	}
	return harness.Failed(protocol.ErrorCodeHarnessUnavailable, "ハーネスからのイベントストリームが途中で終了しました", nil)
}

// flush はまだ保存していない本文を 1 つのパートにして保存する。
func (t *chatTask) flush(ctx context.Context) {
	if t.pending.Len() == 0 {
		return
	}
	text := t.pending.String()
	t.pending.Reset()
	t.appendPart(ctx, protocol.Part{Kind: protocol.PartKindText, Text: text})
}

// upsertTool は同じ toolId のパートがあれば上書きし、なければ足す。
func (t *chatTask) upsertTool(ctx context.Context, part protocol.Part) {
	entries, err := t.c.dc.Store.ListParts(ctx, t.sessionID, t.seq)
	if err != nil {
		slog.Warn("パートの一覧を読めません", "session", t.sessionID, "seq", t.seq, "error", err)
		return
	}
	for _, e := range entries {
		if e.Part.Kind == protocol.PartKindTool && e.Part.ToolID == part.ToolID {
			if err := t.c.dc.Store.PutPart(ctx, t.sessionID, t.seq, e.PartNo, part); err != nil {
				slog.Warn("tool のパートを上書きできません", "session", t.sessionID, "seq", t.seq, "partNo", e.PartNo, "error", err)
			}
			return
		}
	}
	t.appendPart(ctx, part)
}

func (t *chatTask) appendPart(ctx context.Context, part protocol.Part) {
	if _, err := t.c.dc.Store.AppendPart(ctx, t.sessionID, t.seq, part); err != nil {
		slog.Warn("チャットのパートを保存できません", "session", t.sessionID, "seq", t.seq, "error", err)
	}
}

func histStatus(s protocol.ChatStatus) protocol.HistStatus {
	switch s {
	case protocol.ChatStatusCompleted:
		return protocol.HistStatusComplete
	case protocol.ChatStatusAborted:
		return protocol.HistStatusInterrupted
	default:
		return protocol.HistStatusFailed
	}
}
