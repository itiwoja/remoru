package harness

import (
	"context"
	"errors"
	"os"
	"sync"
	"time"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/host/internal/id"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

// LoginTimeout はアカウントでのログインの期限（01「AI のプロバイダー登録」）。テストで短くする。
var LoginTimeout = 10 * time.Minute

// UsageCacheTTL は `ai.usage` のホスト側キャッシュの有効期間（01「AI の使用量」）。テストで短くする。
var UsageCacheTTL = 60 * time.Second

// Service は `ai.models` / `ai.commands` / `ai.providers` / `ai.provider.*` / `ai.login.*` / `ai.usage` を処理する。
type Service struct {
	dc        *dispatch.Context
	harnesses []Harness

	loginMu sync.Mutex
	login   *loginRun

	usageMu    sync.Mutex
	usageCache map[protocol.HarnessKind]usageCacheEntry
}

type usageCacheEntry struct {
	items   []protocol.AiProviderUsage
	fetched time.Time
}

// loginRun は進行中のログイン（同時に 1 つだけ）。
type loginRun struct {
	id      string
	cancel  context.CancelFunc
	answers chan protocol.AiLoginAnswer
	// 答えを待っている入力の求め
	prompts map[string]bool
	done    chan struct{}
}

// NewService は Service を作る。
func NewService(dc *dispatch.Context, harnesses ...Harness) *Service {
	return &Service{dc: dc, harnesses: harnesses}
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

// Handle は `ai.*` のリクエストを処理する。
func (s *Service) Handle(ctx context.Context, req protocol.Envelope) {
	switch req.Type {
	case "ai.models":
		s.models(ctx, req)
	case "ai.commands":
		s.commands(ctx, req)
	case "ai.providers":
		var p protocol.AiProviders
		if !s.dc.Decode(req, &p) {
			return
		}
		s.replyProviders(ctx, req, p.Harness, nil)
	case "ai.provider.save":
		var p protocol.AiProviderSave
		if !s.dc.Decode(req, &p) {
			return
		}
		s.replyProviders(ctx, req, p.Harness, func(h Harness) error { return h.SaveProvider(ctx, p) })
	case "ai.provider.delete":
		var p protocol.AiProviderDelete
		if !s.dc.Decode(req, &p) {
			return
		}
		s.replyProviders(ctx, req, p.Harness, func(h Harness) error { return h.DeleteProvider(ctx, p.ID) })
	case "ai.login.start":
		s.loginStart(req)
	case "ai.login.answer":
		s.loginAnswer(req)
	case "ai.login.cancel":
		s.loginCancel(req)
	case "ai.usage":
		s.usage(ctx, req)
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

func (s *Service) commands(ctx context.Context, req protocol.Envelope) {
	var p protocol.AiCommands
	if !s.dc.Decode(req, &p) {
		return
	}
	// コマンドはワークツリーごとに違う（プロジェクトの拡張・テンプレート・スキル）ため
	// セッションから作業ディレクトリを引く（ハーネスの指定が無ければリポジトリの既定）
	sess, err := s.dc.Store.GetSession(ctx, p.SessionID)
	if errors.Is(err, store.ErrNotFound) {
		s.dc.ReplyError(req, protocol.ErrorCodeNotFound, "指定されたセッションが見つかりません", nil)
		return
	} else if err != nil {
		s.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
		return
	}
	repo, err := s.dc.Store.GetRepo(ctx, sess.RepoID)
	if errors.Is(err, store.ErrNotFound) {
		s.dc.ReplyError(req, protocol.ErrorCodeNotFound, "指定されたリポジトリが見つかりません", nil)
		return
	} else if err != nil {
		s.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
		return
	}
	kind := repo.DefaultHarness
	if p.Harness != nil && *p.Harness != "" {
		kind = *p.Harness
	}
	h := s.harness(req, kind)
	if h == nil {
		return
	}
	if fi, err := os.Stat(sess.WorktreePath); err != nil || !fi.IsDir() {
		s.dc.ReplyError(req, protocol.ErrorCodeNotFound, "ワークツリーのディレクトリが存在しません", nil)
		return
	}
	commands, err := h.Commands(ctx, sess.WorktreePath)
	if err != nil {
		he := AsError(err)
		s.dc.ReplyError(req, he.Code(), he.Error(), nil)
		return
	}
	if commands == nil {
		commands = []protocol.AiCommand{}
	}
	s.dc.ReplyOK(req, protocol.AiCommandsResponse{Commands: commands})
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

// replyProviders は change（nil なら何もしない）を行ってから、プロバイダの一覧を応答する。
// エラーの文言は SafeMessage にとどめ、API キーが混ざらないようにする。
func (s *Service) replyProviders(ctx context.Context, req protocol.Envelope, kind protocol.HarnessKind, change func(Harness) error) {
	h := s.harness(req, kind)
	if h == nil {
		return
	}
	if change != nil {
		if err := change(h); err != nil {
			he := AsError(err)
			msg := he.SafeMessage()
			if he.Kind == KindInvalidParam || he.Kind == KindNotFound {
				msg = he.Error()
			}
			s.dc.ReplyError(req, he.Code(), msg, nil)
			return
		}
		s.invalidateUsageCache(kind)
	}
	res, err := h.Providers(ctx)
	if err != nil {
		he := AsError(err)
		s.dc.ReplyError(req, he.Code(), he.SafeMessage(), nil)
		return
	}
	if res.Providers == nil {
		res.Providers = []protocol.AiProvider{}
	}
	if res.CustomAPIs == nil {
		res.CustomAPIs = []string{}
	}
	s.dc.ReplyOK(req, res)
}

func (s *Service) loginStart(req protocol.Envelope) {
	var p protocol.AiLoginStart
	if !s.dc.Decode(req, &p) {
		return
	}
	h := s.harness(req, p.Harness)
	if h == nil {
		return
	}
	if p.ProviderID == "" {
		s.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "providerId がありません", nil)
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), LoginTimeout)
	run := &loginRun{
		id:      id.New(),
		cancel:  cancel,
		answers: make(chan protocol.AiLoginAnswer, 4),
		prompts: map[string]bool{},
		done:    make(chan struct{}),
	}
	s.loginMu.Lock()
	prev := s.login
	s.login = run
	s.loginMu.Unlock()
	if prev != nil {
		// 前のログインは取り消し、その done を送り終えてから始める
		prev.cancel()
		<-prev.done
	}
	s.dc.ReplyOK(req, protocol.AiLoginStartResponse{LoginID: run.id})
	go s.runLogin(ctx, h, p.ProviderID, run)
}

func (s *Service) runLogin(ctx context.Context, h Harness, providerID string, run *loginRun) {
	defer close(run.done)
	defer run.cancel()
	send := func(step protocol.AiLoginStep) {
		s.dc.SendEvent("ai.login.step", protocol.AiLoginStepEvent{LoginID: run.id, Step: step})
	}
	err := h.Login(ctx, providerID, LoginIO{
		Step: func(step protocol.AiLoginStep) {
			s.loginMu.Lock()
			switch step.Kind {
			case protocol.AiLoginStepPrompt:
				run.prompts[step.PromptID] = true
			case protocol.AiLoginStepPromptClosed:
				delete(run.prompts, step.PromptID)
			}
			s.loginMu.Unlock()
			send(step)
		},
		Answers: run.answers,
	})
	s.loginMu.Lock()
	if s.login == run {
		s.login = nil
	}
	s.loginMu.Unlock()
	done := protocol.AiLoginStep{Kind: protocol.AiLoginStepDone, Status: protocol.AiLoginCompleted}
	switch {
	case err == nil:
	case errors.Is(err, context.Canceled):
		done.Status = protocol.AiLoginCancelled
	case errors.Is(err, context.DeadlineExceeded):
		done.Status, done.Error = protocol.AiLoginFailed, "ログインの期限が切れました"
	default:
		he := AsError(err)
		done.Status, done.Error = protocol.AiLoginFailed, he.SafeMessage()
		// ハーネスが返したログインの失敗の理由（期限切れ・拒否など）は見せる
		if he.Kind == KindCommandFailed || he.Kind == KindInvalidParam {
			done.Error = he.Error()
		}
	}
	if err == nil {
		s.invalidateUsageCache(h.Kind())
	}
	send(done)
}

func (s *Service) loginAnswer(req protocol.Envelope) {
	var p protocol.AiLoginAnswer
	if !s.dc.Decode(req, &p) {
		return
	}
	s.loginMu.Lock()
	run := s.login
	ok := run != nil && run.id == p.LoginID && run.prompts[p.PromptID]
	if ok {
		delete(run.prompts, p.PromptID)
	}
	s.loginMu.Unlock()
	if !ok {
		s.dc.ReplyError(req, protocol.ErrorCodeNotFound, "答える入力の求めがありません", nil)
		return
	}
	select {
	case run.answers <- p:
	case <-run.done:
	}
	s.dc.ReplyEmpty(req)
}

func (s *Service) loginCancel(req protocol.Envelope) {
	var p protocol.AiLoginCancel
	if !s.dc.Decode(req, &p) {
		return
	}
	s.loginMu.Lock()
	run := s.login
	s.loginMu.Unlock()
	if run != nil && run.id == p.LoginID {
		run.cancel()
	}
	s.dc.ReplyEmpty(req)
}

func (s *Service) invalidateUsageCache(kind protocol.HarnessKind) {
	s.usageMu.Lock()
	delete(s.usageCache, kind)
	s.usageMu.Unlock()
}

func (s *Service) usage(ctx context.Context, req protocol.Envelope) {
	var p protocol.AiUsage
	if !s.dc.Decode(req, &p) {
		return
	}
	if p.Harness != nil && *p.Harness != "" {
		h := s.harness(req, *p.Harness)
		if h == nil {
			return
		}
		items, err := s.usageForHarness(ctx, h, p.Force)
		if err != nil {
			he := AsError(err)
			s.dc.ReplyError(req, he.Code(), he.SafeMessage(), nil)
			return
		}
		s.dc.ReplyOK(req, protocol.AiUsageResponse{Providers: normalizeUsageItems(items)})
		return
	}

	type result struct {
		items []protocol.AiProviderUsage
		err   error
	}
	results := make([]result, len(s.harnesses))
	var wg sync.WaitGroup
	for i, h := range s.harnesses {
		wg.Go(func() {
			items, err := s.usageForHarness(ctx, h, p.Force)
			results[i] = result{items: items, err: err}
		})
	}
	wg.Wait()

	out := []protocol.AiProviderUsage{}
	now := time.Now().UTC().Format(time.RFC3339)
	for i, r := range results {
		if r.err != nil {
			he := AsError(r.err)
			if he.Kind == KindCLINotFound {
				continue
			}
			msg := he.SafeMessage()
			kind := s.harnesses[i].Kind()
			out = append(out, protocol.AiProviderUsage{
				Harness:   kind,
				Name:      string(kind),
				KeyStatus: protocol.AiKeyStatusNone,
				Status:    protocol.AiUsageStatusError,
				Windows:   []protocol.AiUsageWindow{},
				FetchedAt: now,
				Error:     &msg,
			})
			continue
		}
		out = append(out, normalizeUsageItems(r.items)...)
	}
	s.dc.ReplyOK(req, protocol.AiUsageResponse{Providers: out})
}

func (s *Service) usageForHarness(ctx context.Context, h Harness, force bool) ([]protocol.AiProviderUsage, error) {
	kind := h.Kind()
	if !force && UsageCacheTTL > 0 {
		s.usageMu.Lock()
		entry, ok := s.usageCache[kind]
		s.usageMu.Unlock()
		if ok && time.Since(entry.fetched) < UsageCacheTTL {
			return cloneUsageItems(entry.items), nil
		}
	}
	items, err := h.Usage(ctx)
	if err != nil {
		return nil, err
	}
	norm := normalizeUsageItems(items)
	if UsageCacheTTL > 0 {
		s.usageMu.Lock()
		if s.usageCache == nil {
			s.usageCache = map[protocol.HarnessKind]usageCacheEntry{}
		}
		s.usageCache[kind] = usageCacheEntry{items: cloneUsageItems(norm), fetched: time.Now()}
		s.usageMu.Unlock()
	}
	return norm, nil
}

func normalizeUsageItems(items []protocol.AiProviderUsage) []protocol.AiProviderUsage {
	if len(items) == 0 {
		return []protocol.AiProviderUsage{}
	}
	out := make([]protocol.AiProviderUsage, len(items))
	for i, it := range items {
		if it.Windows == nil {
			it.Windows = []protocol.AiUsageWindow{}
		}
		out[i] = it
	}
	return out
}

func cloneUsageItems(items []protocol.AiProviderUsage) []protocol.AiProviderUsage {
	if len(items) == 0 {
		return []protocol.AiProviderUsage{}
	}
	out := make([]protocol.AiProviderUsage, len(items))
	for i, it := range items {
		if len(it.Windows) > 0 {
			w := make([]protocol.AiUsageWindow, len(it.Windows))
			copy(w, it.Windows)
			it.Windows = w
		} else {
			it.Windows = []protocol.AiUsageWindow{}
		}
		out[i] = it
	}
	return out
}
