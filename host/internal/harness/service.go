package harness

import (
	"context"
	"errors"
	"log/slog"
	"strings"
	"sync"
	"time"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/internal/protocol"
)

const (
	// 進行中のサインインを止めて、終わるのを待つ上限
	signinCancelWait = 20 * time.Second
	// 認証コードを渡してから、CLI がトークンを受け取って保存し終えるまで待つ上限
	defaultCodeExchangeTimeout = 60 * time.Second
)

const msgSuperseded = "別のサインイン処理により中断されました"

// Service は `ai.models`・`ai.signin.*` を処理する。CLI を待つ処理はリクエストごとに別の goroutine で動く。
type Service struct {
	dc        *dispatch.Context
	harnesses []Harness
	signins   signinRegistry
	// 認証コードを渡したあと完了を待つ上限（テストで短くする）
	CodeExchangeTimeout time.Duration
}

// NewService は Service を作る。harnesses の順が `ai.signin.status` の順になる。
func NewService(dc *dispatch.Context, harnesses ...Harness) *Service {
	return &Service{dc: dc, harnesses: harnesses, CodeExchangeTimeout: defaultCodeExchangeTimeout}
}

// Kinds は使えるハーネスの種類（`conn.welcome` の `capabilities`）。
func (s *Service) Kinds() []protocol.HarnessKind {
	out := make([]protocol.HarnessKind, 0, len(s.harnesses))
	for _, h := range s.harnesses {
		out = append(out, h.Kind())
	}
	return out
}

// Get は種類からハーネスを探す。
func (s *Service) Get(kind protocol.HarnessKind) Harness {
	for _, h := range s.harnesses {
		if h.Kind() == kind {
			return h
		}
	}
	return nil
}

// Close は進行中のサインインをすべて止める。
func (s *Service) Close() { s.signins.cancelAll() }

// Handle は `ai.*` のリクエストを処理する。
func (s *Service) Handle(ctx context.Context, req protocol.Envelope) {
	switch req.Type {
	case "ai.models":
		s.models(ctx, req)
	case "ai.signin.begin":
		s.signinBegin(req)
	case "ai.signin.token":
		s.signinToken(ctx, req)
	case "ai.signin.status":
		s.signinStatus(ctx, req)
	default:
		s.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "未対応のメッセージ種別です: "+req.Type, nil)
	}
}

func (s *Service) harness(req protocol.Envelope, kind protocol.HarnessKind) Harness {
	h := s.Get(kind)
	if h == nil {
		s.dc.ReplyError(req, protocol.ErrorCodeHarnessUnavailable, "指定されたハーネスは利用できません", nil)
	}
	return h
}

func (s *Service) models(ctx context.Context, req protocol.Envelope) {
	var p protocol.AiModels
	if !s.dc.Decode(req, &p) {
		return
	}
	h := s.harness(req, p.Harness)
	if h == nil {
		return
	}
	models, err := h.Models(ctx)
	if err != nil {
		he := AsError(err)
		s.dc.ReplyError(req, he.Code(), he.Error(), nil)
		return
	}
	s.dc.ReplyOK(req, protocol.AiModelsResponse{Models: models})
}

func (s *Service) signinBegin(req protocol.Envelope) {
	var p protocol.AiSigninBegin
	if !s.dc.Decode(req, &p) {
		return
	}
	h := s.harness(req, p.Harness)
	if h == nil {
		return
	}
	provider := normalizeProvider(p.Provider)
	// サインインはリクエストより長く続くので、リクエストの ctx とは切り離す
	e, sctx := s.signins.begin(p.Harness, provider)
	res, err := h.SigninBegin(sctx, provider)
	switch {
	case err != nil:
		current := s.signins.isCurrent(e)
		s.signins.release(e)
		if !current || errors.Is(err, context.Canceled) {
			s.dc.ReplyError(req, protocol.ErrorCodeHarnessUnavailable, msgSuperseded, nil)
			return
		}
		he := AsError(err)
		s.dc.ReplyError(req, he.Code(), he.SafeMessage(), nil)
	case res.AlreadySignedIn || res.Pending == nil:
		current := s.signins.isCurrent(e)
		s.signins.release(e)
		st := s.collectStatuses(context.Background())
		if current {
			s.dc.JournalEvent(context.Background(), "ai.signin.status", st)
		}
		s.dc.ReplyOK(req, st)
	default:
		pending := res.Pending
		current := s.signins.attach(e, pending.Code)
		if !current {
			e.cancel()
			select {
			case <-pending.Done:
			case <-time.After(signinCancelWait):
			}
			s.signins.release(e)
			s.dc.ReplyError(req, protocol.ErrorCodeHarnessUnavailable, msgSuperseded, nil)
			return
		}
		s.dc.ReplyOK(req, pending.Response)
		go s.watchSignin(e, pending, p.Harness)
	}
}

// watchSignin はログインの結果を待ち、状態の変化を配信する。
func (s *Service) watchSignin(e *signinEntry, pending *Pending, kind protocol.HarnessKind) {
	out, ok := <-pending.Done
	if !ok {
		out = SigninOutcome{Kind: SigninCancelled}
	}
	current, claimed := s.signins.finish(e, out)
	s.signins.release(e)
	// 認証コードで引き取られたものは、引き取った側（ai.signin.token の応答）が知らせる
	if !current || claimed {
		return
	}
	ctx := context.Background()
	switch out.Kind {
	case SigninCompleted:
		s.dc.JournalEvent(ctx, "ai.signin.status", s.collectStatuses(ctx))
	case SigninExpired:
		slog.Warn("サインイン URL の有効期限が切れました", "harness", kind)
		s.dc.SendErrorEvent("ai.signin.status", s.collectStatuses(ctx),
			dispatch.ErrBody(protocol.ErrorCodeInvalidParam, "サインイン URL の有効期限が切れました", nil))
	case SigninFailed:
		slog.Warn("サインイン処理が失敗しました", "harness", kind)
		s.dc.SendErrorEvent("ai.signin.status", s.collectStatuses(ctx),
			dispatch.ErrBody(protocol.ErrorCodeHarnessUnavailable, "サインイン処理が失敗しました", nil))
	}
}

func (s *Service) signinToken(ctx context.Context, req protocol.Envelope) {
	var p protocol.AiSigninToken
	if !s.dc.Decode(req, &p) {
		return
	}
	h := s.harness(req, p.Harness)
	if h == nil {
		return
	}
	token, err := ValidateToken(p.Token)
	if err != nil {
		he := AsError(err)
		s.dc.ReplyError(req, he.Code(), he.SafeMessage(), nil)
		return
	}
	provider := normalizeProvider(p.Provider)
	if provider != "" {
		if _, err := ValidateProvider(provider); err != nil {
			he := AsError(err)
			s.dc.ReplyError(req, he.Code(), he.SafeMessage(), nil)
			return
		}
	}
	if p.Harness == protocol.HarnessKindPi && provider == "" {
		s.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "サインインのパラメータが不正です", nil)
		return
	}
	if LooksLikeOAuthCode(token) {
		if c := s.signins.claimCode(p.Harness, provider); c != nil {
			s.completeCodeSignin(req, token, c)
			return
		}
		if p.Harness == protocol.HarnessKindPi {
			s.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "サインインのコード入力待ちが進行していないか、有効期限が切れました", nil)
			return
		}
	}
	if !s.signins.cancelAndWait(p.Harness, provider, signinCancelWait) {
		s.dc.ReplyError(req, protocol.ErrorCodeHarnessUnavailable, "進行中のサインインを停止できなかったため、トークンを登録しませんでした", nil)
		return
	}
	if err := h.SigninToken(ctx, provider, p.Token); err != nil {
		he := AsError(err)
		s.dc.ReplyError(req, he.Code(), he.SafeMessage(), nil)
		return
	}
	st := s.collectStatuses(ctx)
	s.dc.JournalEvent(ctx, "ai.signin.status", st)
	s.dc.ReplyOK(req, st)
}

// completeCodeSignin は認証コードを進行中のログインへ渡し、CLI が終えるまで待って応える。
func (s *Service) completeCodeSignin(req protocol.Envelope, code string, c *signinEntry) {
	ctx := context.Background()
	limit := s.CodeExchangeTimeout
	if err := c.code(ctx, code); err != nil {
		limit = time.Second
	}
	waitFinished := func() {
		select {
		case <-c.finished:
		case <-time.After(signinCancelWait):
		}
	}
	timer := time.NewTimer(limit)
	defer timer.Stop()
	var out SigninOutcome
	select {
	case <-c.outcomeSet:
		out = c.outcome
	case <-timer.C:
		c.cancel()
		waitFinished()
		s.dc.ReplyError(req, protocol.ErrorCodeHarnessUnavailable, "認証コードの確認がタイムアウトしました", nil)
		return
	}
	waitFinished()
	switch out.Kind {
	case SigninCompleted:
		st := s.collectStatuses(ctx)
		s.dc.JournalEvent(ctx, "ai.signin.status", st)
		s.dc.ReplyOK(req, st)
	case SigninExpired:
		s.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "サインイン URL の有効期限が切れました", nil)
	case SigninFailed:
		s.dc.ReplyError(req, protocol.ErrorCodeHarnessUnavailable, "サインイン処理が失敗しました", nil)
	default:
		s.dc.ReplyError(req, protocol.ErrorCodeHarnessUnavailable, msgSuperseded, nil)
	}
}

func (s *Service) signinStatus(ctx context.Context, req protocol.Envelope) {
	if d := strings.TrimSpace(string(req.Data)); d != "" && d != "null" && !strings.HasPrefix(d, "{") {
		s.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "ai.signin.status のパラメータが不正です", nil)
		return
	}
	s.dc.ReplyOK(req, s.collectStatuses(ctx))
}

// collectStatuses はすべてのハーネスのサインイン状態を集める。取れなければ未サインインとして扱う。
func (s *Service) collectStatuses(ctx context.Context) protocol.AiSigninStatusResponse {
	results := make([][]protocol.HarnessStatus, len(s.harnesses))
	var wg sync.WaitGroup
	for i, h := range s.harnesses {
		wg.Go(func() {
			list, err := h.SigninStatus(ctx)
			if err != nil {
				slog.Warn("ハーネスのサインイン状態を取れないため、未サインインとして扱います", "harness", h.Kind(), "code", AsError(err).Code())
			}
			if err != nil || len(list) == 0 {
				list = []protocol.HarnessStatus{{Harness: h.Kind(), SignedIn: false}}
			}
			results[i] = list
		})
	}
	wg.Wait()
	out := protocol.AiSigninStatusResponse{Statuses: []protocol.HarnessStatus{}}
	for _, r := range results {
		out.Statuses = append(out.Statuses, r...)
	}
	return out
}

func normalizeProvider(p *string) string {
	if p == nil {
		return ""
	}
	return strings.TrimSpace(*p)
}

// signinEntry は進行中（開始中を含む）のログイン 1 件。
type signinEntry struct {
	harness  protocol.HarnessKind
	provider string
	cancel   context.CancelFunc
	// 以下は signinRegistry.mu で守る
	superseded  bool
	code        CodeSubmitter
	codeClaimed bool
	outcome     SigninOutcome
	outcomeSet  chan struct{}
	// release で閉じる（子プロセスの停止まで終わった）
	finished chan struct{}
}

// signinRegistry は進行中のログインの一覧。同じ対象で新しく始めたら、前のものを止める。
type signinRegistry struct {
	mu      sync.Mutex
	entries []*signinEntry
}

// overlaps は 2 つのログインが同じ対象か。
func overlaps(ha protocol.HarnessKind, pa string, hb protocol.HarnessKind, pb string) bool {
	if ha != hb {
		return false
	}
	switch ha {
	case protocol.HarnessKindClaudeCode:
		// Claude Code はプロバイダを区別しない
		return true
	case protocol.HarnessKindPi:
		// Pi はプロバイダごと（未指定は不正な要求なので既存を止めない）
		return pa != "" && pa == pb
	default:
		// OpenCode は片方が省略なら全体、両方指定なら一致したときだけ
		return pa == "" || pb == "" || pa == pb
	}
}

func (r *signinRegistry) begin(h protocol.HarnessKind, provider string) (*signinEntry, context.Context) {
	ctx, cancel := context.WithCancel(context.Background())
	e := &signinEntry{harness: h, provider: provider, cancel: cancel, outcomeSet: make(chan struct{}), finished: make(chan struct{})}
	r.mu.Lock()
	defer r.mu.Unlock()
	for _, o := range r.entries {
		if overlaps(o.harness, o.provider, h, provider) {
			o.superseded = true
			o.cancel()
		}
	}
	r.entries = append(r.entries, e)
	return e, ctx
}

func (r *signinRegistry) isCurrent(e *signinEntry) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.has(e) && !e.superseded
}

func (r *signinRegistry) has(e *signinEntry) bool {
	for _, o := range r.entries {
		if o == e {
			return true
		}
	}
	return false
}

// attach は認証コードの受け口を付ける。まだ最新なら true。
func (r *signinRegistry) attach(e *signinEntry, code CodeSubmitter) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	if !r.has(e) || e.superseded {
		return false
	}
	e.code = code
	return true
}

// finish は結果を置く。返り値は（最新だったか、認証コードで引き取られていたか）。
func (r *signinRegistry) finish(e *signinEntry, out SigninOutcome) (current, claimed bool) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if !r.has(e) {
		return false, false
	}
	e.outcome = out
	close(e.outcomeSet)
	return !e.superseded, e.codeClaimed
}

// claimCode は認証コードを待っているログインを引き取る。
func (r *signinRegistry) claimCode(h protocol.HarnessKind, provider string) *signinEntry {
	r.mu.Lock()
	defer r.mu.Unlock()
	for _, e := range r.entries {
		if overlaps(e.harness, e.provider, h, provider) && !e.superseded && !e.codeClaimed && e.code != nil {
			e.codeClaimed = true
			return e
		}
	}
	return nil
}

// cancelAndWait は対象のログインをすべて止め、終わるまで待つ。待ちきれなければ false。
func (r *signinRegistry) cancelAndWait(h protocol.HarnessKind, provider string, timeout time.Duration) bool {
	deadline := time.Now().Add(timeout)
	for {
		r.mu.Lock()
		var waits []chan struct{}
		for _, e := range r.entries {
			if overlaps(e.harness, e.provider, h, provider) {
				e.superseded = true
				e.cancel()
				waits = append(waits, e.finished)
			}
		}
		r.mu.Unlock()
		if len(waits) == 0 {
			return true
		}
		for _, w := range waits {
			select {
			case <-w:
			case <-time.After(time.Until(deadline)):
				slog.Warn("進行中のサインインの停止を待ちきれませんでした", "harness", h)
				return false
			}
		}
	}
}

// release は一覧から外し、止めるのを待つ側へ知らせる。
func (r *signinRegistry) release(e *signinEntry) {
	r.mu.Lock()
	for i, o := range r.entries {
		if o == e {
			r.entries = append(r.entries[:i], r.entries[i+1:]...)
			break
		}
	}
	r.mu.Unlock()
	e.cancel()
	select {
	case <-e.finished:
	default:
		close(e.finished)
	}
}

func (r *signinRegistry) cancelAll() {
	r.mu.Lock()
	defer r.mu.Unlock()
	for _, e := range r.entries {
		e.superseded = true
		e.cancel()
	}
}
