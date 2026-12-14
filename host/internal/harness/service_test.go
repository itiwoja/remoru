package harness_test

import (
	"context"
	"encoding/json/v2"
	"errors"
	"strings"
	"testing"
	"time"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/host/internal/dispatch/dispatchtest"
	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

type fake struct {
	kind       protocol.HarnessKind
	saved      []protocol.AiProviderSave
	deleted    []string
	usageCalls int
	usageItems []protocol.AiProviderUsage
	usageErr   error
}

func (f *fake) Kind() protocol.HarnessKind {
	if f.kind != "" {
		return f.kind
	}
	return protocol.HarnessKindPi
}
func (f *fake) Models(context.Context) ([]protocol.AiModel, error) {
	d := "medium"
	return []protocol.AiModel{{ID: "google/x", Efforts: []string{"low", "medium"}, DefaultEffort: &d}}, nil
}
func (f *fake) Commands(context.Context, string) ([]protocol.AiCommand, error) {
	return []protocol.AiCommand{{Name: "skill:foo", Description: "foo のスキル", Source: "skill"}}, nil
}
func (f *fake) Resume(context.Context, string) (string, error) {
	return "resumed-session", nil
}
func (f *fake) Providers(context.Context) (protocol.AiProvidersResponse, error) {
	return protocol.AiProvidersResponse{
		Providers:  []protocol.AiProvider{{ID: "anthropic", Name: "Anthropic", KeyStatus: protocol.AiKeyStatusNone}},
		CustomAPIs: []string{"openai-completions"},
	}, nil
}
func (f *fake) SaveProvider(_ context.Context, req protocol.AiProviderSave) error {
	if req.APIKey != nil && *req.APIKey == "bad" {
		return harness.Errorf(harness.KindInvalidParam, "API キーが不正です")
	}
	if req.APIKey != nil && *req.APIKey == "io" {
		return &harness.Error{Kind: harness.KindConfig, Err: errors.New("secret-io-detail")}
	}
	f.saved = append(f.saved, req)
	return nil
}
func (f *fake) DeleteProvider(_ context.Context, id string) error {
	if id == "missing" {
		return harness.Errorf(harness.KindNotFound, "%s は登録されていません", id)
	}
	f.deleted = append(f.deleted, id)
	return nil
}
func (f *fake) Start(harness.RunRequest) (*harness.Run, error) { return nil, errors.New("unused") }
func (f *fake) Usage(context.Context) ([]protocol.AiProviderUsage, error) {
	f.usageCalls++
	if f.usageErr != nil {
		return nil, f.usageErr
	}
	if f.usageItems != nil {
		return f.usageItems, nil
	}
	return []protocol.AiProviderUsage{{
		Harness:    f.Kind(),
		ProviderID: "opencode-go",
		Name:       "OpenCode Go",
		KeyStatus:  protocol.AiKeyStatusAPIKey,
		Status:     protocol.AiUsageStatusOK,
		Windows:    []protocol.AiUsageWindow{{ID: "monthly", Label: "Monthly limit", UsedPercent: harness.FloatPtr(42)}},
		FetchedAt:  "2026-12-14T00:00:00Z",
	}}, nil
}

// Login は入力を 1 つ求め、答えが "ok" なら成功、"fail" なら失敗、取り消されたら ctx.Err() を返す。
func (f *fake) Login(ctx context.Context, providerID string, io harness.LoginIO) error {
	if providerID != "openai-codex" {
		return harness.Errorf(harness.KindInvalidParam, "ログインできません: %s", providerID)
	}
	io.Step(protocol.AiLoginStep{Kind: protocol.AiLoginStepDeviceCode, URL: "https://example.com/device", Code: "ABCD"})
	io.Step(protocol.AiLoginStep{Kind: protocol.AiLoginStepPrompt, PromptID: "p1", Input: protocol.AiLoginInputText, Message: "paste"})
	select {
	case <-ctx.Done():
		return ctx.Err()
	case a := <-io.Answers:
		if a.Value == "fail" {
			return harness.Errorf(harness.KindCommandFailed, "denied")
		}
		return nil
	}
}

func setup(t *testing.T) (*harness.Service, *dispatchtest.Recorder, *dispatch.Context) {
	dc, rec := dispatchtest.Setup(t)
	return harness.NewService(dc, &fake{}), rec, dc
}

func call(t *testing.T, s *harness.Service, rec *dispatchtest.Recorder, typ string, data any) protocol.Envelope {
	t.Helper()
	req := dispatchtest.Req(typ, data)
	go s.Handle(context.Background(), req)
	var got protocol.Envelope
	rec.WaitFor(t, 5*time.Second, func([]protocol.Envelope) bool {
		var ok bool
		got, ok = rec.Reply(req.ID)
		return ok
	})
	return got
}

func errCode(e protocol.Envelope) protocol.ErrorCode {
	if e.Error == nil {
		return ""
	}
	return e.Error.Code
}

func TestModelsAndUnknownHarness(t *testing.T) {
	s, rec, dc := setup(t)
	r := call(t, s, rec, "ai.models", protocol.AiModels{Harness: protocol.HarnessKindPi})
	if m := dispatchtest.Decode[protocol.AiModelsResponse](t, r); len(m.Models) != 1 || m.Models[0].ID != "google/x" {
		t.Fatal(m)
	}
	r = call(t, s, rec, "ai.models", protocol.AiModels{Harness: protocol.HarnessKind("opencode")})
	if errCode(r) != protocol.ErrorCodeHarnessUnavailable {
		t.Fatal(r)
	}
	if k := s.Kinds(); len(k) != 1 || k[0] != protocol.HarnessKindPi {
		t.Fatal(k)
	}
	// ai.commands はセッションのワークツリーでハーネスのコマンドを返す
	ctx := context.Background()
	if err := dc.Store.PutRepo(ctx, store.Repo{ID: "r1", Name: "r1", Path: t.TempDir(), DefaultHarness: protocol.HarnessKindPi}); err != nil {
		t.Fatal(err)
	}
	if _, err := dc.Store.CreateSession(ctx, "r1", "main", "s1", t.TempDir(), 1); err != nil {
		t.Fatal(err)
	}
	r = call(t, s, rec, "ai.commands", protocol.AiCommands{SessionID: "s1"})
	if got := dispatchtest.Decode[protocol.AiCommandsResponse](t, r); len(got.Commands) != 1 || got.Commands[0].Name != "skill:foo" || got.Commands[0].Source != "skill" {
		t.Fatal(got)
	}
	// ハーネスを指定すると、そのハーネスのコマンドを取る（無いハーネスは断る）
	pi := protocol.HarnessKindPi
	r = call(t, s, rec, "ai.commands", protocol.AiCommands{SessionID: "s1", Harness: &pi})
	if got := dispatchtest.Decode[protocol.AiCommandsResponse](t, r); len(got.Commands) != 1 {
		t.Fatal(got)
	}
	cc := protocol.HarnessKindClaudeCode
	r = call(t, s, rec, "ai.commands", protocol.AiCommands{SessionID: "s1", Harness: &cc})
	if errCode(r) != protocol.ErrorCodeHarnessUnavailable {
		t.Fatal(r)
	}
	r = call(t, s, rec, "ai.commands", protocol.AiCommands{SessionID: "missing"})
	if errCode(r) != protocol.ErrorCodeNotFound {
		t.Fatal(r)
	}
	// サインイン用のメッセージ種別は無い
	r = call(t, s, rec, "ai.signin.status", nil)
	if errCode(r) != protocol.ErrorCodeInvalidParam {
		t.Fatal(r)
	}
}

func TestProviders(t *testing.T) {
	dc, rec := dispatchtest.Setup(t)
	f := &fake{}
	s := harness.NewService(dc, f)

	r := call(t, s, rec, "ai.providers", protocol.AiProviders{Harness: protocol.HarnessKindPi})
	got := dispatchtest.Decode[protocol.AiProvidersResponse](t, r)
	if len(got.Providers) != 1 || got.Providers[0].ID != "anthropic" || len(got.CustomAPIs) != 1 {
		t.Fatal(got)
	}

	key := "sk-test"
	r = call(t, s, rec, "ai.provider.save", protocol.AiProviderSave{Harness: protocol.HarnessKindPi, ID: "anthropic", APIKey: &key})
	if r.Error != nil || len(f.saved) != 1 || *f.saved[0].APIKey != "sk-test" {
		t.Fatal(r, f.saved)
	}
	// 応答は一覧と同じ形
	if got := dispatchtest.Decode[protocol.AiProvidersResponse](t, r); len(got.Providers) != 1 {
		t.Fatal(got)
	}

	bad := "bad"
	r = call(t, s, rec, "ai.provider.save", protocol.AiProviderSave{Harness: protocol.HarnessKindPi, ID: "anthropic", APIKey: &bad})
	if errCode(r) != protocol.ErrorCodeInvalidParam {
		t.Fatal(r)
	}
	// 設定の読み書きの失敗は中身を出さない
	io := "io"
	r = call(t, s, rec, "ai.provider.save", protocol.AiProviderSave{Harness: protocol.HarnessKindPi, ID: "anthropic", APIKey: &io})
	if errCode(r) != protocol.ErrorCodeInternal || strings.Contains(r.Error.Message, "secret-io-detail") {
		t.Fatal(r)
	}

	r = call(t, s, rec, "ai.provider.delete", protocol.AiProviderDelete{Harness: protocol.HarnessKindPi, ID: "anthropic"})
	if r.Error != nil || len(f.deleted) != 1 {
		t.Fatal(r)
	}
	r = call(t, s, rec, "ai.provider.delete", protocol.AiProviderDelete{Harness: protocol.HarnessKindPi, ID: "missing"})
	if errCode(r) != protocol.ErrorCodeNotFound {
		t.Fatal(r)
	}
	r = call(t, s, rec, "ai.providers", protocol.AiProviders{Harness: protocol.HarnessKind("opencode")})
	if errCode(r) != protocol.ErrorCodeHarnessUnavailable {
		t.Fatal(r)
	}
}

// loginSteps は loginId の ai.login.step を返す。
func loginSteps(rec *dispatchtest.Recorder, loginID string) []map[string]any {
	var out []map[string]any
	for _, e := range rec.OfType("ai.login.step") {
		var ev struct {
			LoginID string         `json:"loginId"`
			Step    map[string]any `json:"step"`
		}
		if json.Unmarshal(e.Data, &ev) == nil && ev.LoginID == loginID {
			out = append(out, ev.Step)
		}
	}
	return out
}

func waitDone(t *testing.T, rec *dispatchtest.Recorder, loginID string) map[string]any {
	t.Helper()
	var done map[string]any
	rec.WaitFor(t, 5*time.Second, func([]protocol.Envelope) bool {
		for _, s := range loginSteps(rec, loginID) {
			if s["kind"] == "done" {
				done = s
				return true
			}
		}
		return false
	})
	return done
}

func waitPrompt(t *testing.T, rec *dispatchtest.Recorder, loginID string) {
	t.Helper()
	rec.WaitFor(t, 5*time.Second, func([]protocol.Envelope) bool {
		for _, s := range loginSteps(rec, loginID) {
			if s["kind"] == "prompt" {
				return true
			}
		}
		return false
	})
}

func TestLogin(t *testing.T) {
	s, rec, _ := setup(t)
	start := func() string {
		r := call(t, s, rec, "ai.login.start", protocol.AiLoginStart{Harness: protocol.HarnessKindPi, ProviderID: "openai-codex"})
		if r.Error != nil {
			t.Fatal(r)
		}
		return dispatchtest.Decode[protocol.AiLoginStartResponse](t, r).LoginID
	}

	// 入力に答えると完了する
	id1 := start()
	waitPrompt(t, rec, id1)
	steps := loginSteps(rec, id1)
	if steps[0]["kind"] != "device_code" || steps[0]["code"] != "ABCD" {
		t.Fatal(steps)
	}
	// 求めていない入力は NOT_FOUND
	r := call(t, s, rec, "ai.login.answer", protocol.AiLoginAnswer{LoginID: id1, PromptID: "p9", Value: "x"})
	if errCode(r) != protocol.ErrorCodeNotFound {
		t.Fatal(r)
	}
	r = call(t, s, rec, "ai.login.answer", protocol.AiLoginAnswer{LoginID: id1, PromptID: "p1", Value: "ok"})
	if r.Error != nil {
		t.Fatal(r)
	}
	if d := waitDone(t, rec, id1); d["status"] != "completed" || d["error"] != nil {
		t.Fatal(d)
	}
	// 同じ入力に 2 回は答えられない
	r = call(t, s, rec, "ai.login.answer", protocol.AiLoginAnswer{LoginID: id1, PromptID: "p1", Value: "ok"})
	if errCode(r) != protocol.ErrorCodeNotFound {
		t.Fatal(r)
	}

	// ハーネスの失敗の理由を出す
	id2 := start()
	waitPrompt(t, rec, id2)
	call(t, s, rec, "ai.login.answer", protocol.AiLoginAnswer{LoginID: id2, PromptID: "p1", Value: "fail"})
	if d := waitDone(t, rec, id2); d["status"] != "failed" || !strings.Contains(d["error"].(string), "denied") {
		t.Fatal(d)
	}

	// キャンセル
	id3 := start()
	waitPrompt(t, rec, id3)
	if r := call(t, s, rec, "ai.login.cancel", protocol.AiLoginCancel{LoginID: id3}); r.Error != nil {
		t.Fatal(r)
	}
	if d := waitDone(t, rec, id3); d["status"] != "cancelled" {
		t.Fatal(d)
	}

	// 新しく始めると前のものは取り消す
	id4 := start()
	waitPrompt(t, rec, id4)
	id5 := start()
	if d := waitDone(t, rec, id4); d["status"] != "cancelled" {
		t.Fatal(d)
	}
	waitPrompt(t, rec, id5)
	call(t, s, rec, "ai.login.cancel", protocol.AiLoginCancel{LoginID: id5})
	waitDone(t, rec, id5)

	// ログインできないプロバイダーは失敗で終わる
	id6 := func() string {
		r := call(t, s, rec, "ai.login.start", protocol.AiLoginStart{Harness: protocol.HarnessKindPi, ProviderID: "anthropic"})
		return dispatchtest.Decode[protocol.AiLoginStartResponse](t, r).LoginID
	}()
	if d := waitDone(t, rec, id6); d["status"] != "failed" {
		t.Fatal(d)
	}
}

func TestLoginTimeout(t *testing.T) {
	old := harness.LoginTimeout
	harness.LoginTimeout = 50 * time.Millisecond
	t.Cleanup(func() { harness.LoginTimeout = old })
	s, rec, _ := setup(t)
	r := call(t, s, rec, "ai.login.start", protocol.AiLoginStart{Harness: protocol.HarnessKindPi, ProviderID: "openai-codex"})
	id := dispatchtest.Decode[protocol.AiLoginStartResponse](t, r).LoginID
	if d := waitDone(t, rec, id); d["status"] != "failed" || d["error"] == nil {
		t.Fatal(d)
	}
}

func TestUsage(t *testing.T) {
	dc, rec := dispatchtest.Setup(t)
	fPi := &fake{kind: protocol.HarnessKindPi}
	fClaude := &fake{
		kind: protocol.HarnessKindClaudeCode,
		usageItems: []protocol.AiProviderUsage{{
			Harness:    protocol.HarnessKindClaudeCode,
			ProviderID: "anthropic",
			Name:       "Anthropic",
			KeyStatus:  protocol.AiKeyStatusOAuth,
			Status:     protocol.AiUsageStatusOK,
			FetchedAt:  "2026-12-14T00:00:00Z",
		}},
	}
	fAgy := &fake{
		kind:     protocol.HarnessKindAntigravity,
		usageErr: &harness.Error{Kind: harness.KindCLINotFound, Msg: "agy"},
	}
	s := harness.NewService(dc, fPi, fClaude, fAgy)

	// 全ハーネス取得：CLI 未導入（fAgy）はスキップされ、Pi と Claude の結果が返る
	r := call(t, s, rec, "ai.usage", protocol.AiUsage{})
	res := dispatchtest.Decode[protocol.AiUsageResponse](t, r)
	if len(res.Providers) != 2 || res.Providers[0].Harness != protocol.HarnessKindPi || res.Providers[1].Harness != protocol.HarnessKindClaudeCode {
		t.Fatalf("unexpected providers: %+v", res.Providers)
	}
	if res.Providers[1].Windows == nil {
		t.Fatal("windows should be normalized to non-nil slice")
	}
	if fPi.usageCalls != 1 || fClaude.usageCalls != 1 {
		t.Fatalf("expected 1 call each, got pi=%d claude=%d", fPi.usageCalls, fClaude.usageCalls)
	}

	// キャッシュヒット：force なしなら再呼び出しされない
	kindPi := protocol.HarnessKindPi
	r = call(t, s, rec, "ai.usage", protocol.AiUsage{Harness: &kindPi})
	res = dispatchtest.Decode[protocol.AiUsageResponse](t, r)
	if len(res.Providers) != 1 || fPi.usageCalls != 1 {
		t.Fatalf("expected cache hit, calls=%d providers=%+v", fPi.usageCalls, res.Providers)
	}

	// force: true なら再取得される
	r = call(t, s, rec, "ai.usage", protocol.AiUsage{Harness: &kindPi, Force: true})
	_ = dispatchtest.Decode[protocol.AiUsageResponse](t, r)
	if fPi.usageCalls != 2 {
		t.Fatalf("expected force refresh, calls=%d", fPi.usageCalls)
	}

	// ai.provider.save するとキャッシュが破棄され、次の ai.usage で再取得される
	key := "sk-test"
	_ = call(t, s, rec, "ai.provider.save", protocol.AiProviderSave{Harness: protocol.HarnessKindPi, ID: "openai", APIKey: &key})
	_ = call(t, s, rec, "ai.usage", protocol.AiUsage{Harness: &kindPi})
	if fPi.usageCalls != 3 {
		t.Fatalf("expected cache invalidation on save, calls=%d", fPi.usageCalls)
	}

	// 未対応ハーネス指定は HARNESS_UNAVAILABLE
	unknown := protocol.HarnessKind("unknown")
	r = call(t, s, rec, "ai.usage", protocol.AiUsage{Harness: &unknown})
	if r.Error == nil || r.Error.Code != protocol.ErrorCodeHarnessUnavailable {
		t.Fatalf("expected HARNESS_UNAVAILABLE, got %+v", r.Error)
	}
}
