package harness_test

import (
	"context"
	"errors"
	"sync"
	"testing"
	"time"

	"github.com/itiwoja/remoru/host/internal/dispatch/dispatchtest"
	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

type fake struct {
	mu        sync.Mutex
	signedIn  map[string]bool
	statusErr error
	begin     func(ctx context.Context, provider string) (harness.SigninBeginResult, error)
	tokens    []string
}

func (f *fake) Kind() protocol.HarnessKind { return protocol.HarnessKindPi }
func (f *fake) Models(context.Context) ([]protocol.AiModel, error) {
	d := "medium"
	return []protocol.AiModel{{ID: "google/x", Efforts: []string{"low", "medium"}, DefaultEffort: &d}}, nil
}
func (f *fake) SigninStatus(context.Context) ([]protocol.HarnessStatus, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.statusErr != nil {
		return nil, f.statusErr
	}
	p := "google"
	return []protocol.HarnessStatus{{Harness: protocol.HarnessKindPi, Provider: &p, SignedIn: f.signedIn["google"]}}, nil
}
func (f *fake) SigninBegin(ctx context.Context, provider string) (harness.SigninBeginResult, error) {
	return f.begin(ctx, provider)
}
func (f *fake) SigninToken(_ context.Context, provider, token string) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.tokens = append(f.tokens, provider+"="+token)
	f.signedIn[provider] = true
	return nil
}
func (f *fake) Start(harness.RunRequest) (*harness.Run, error) { return nil, errors.New("unused") }

func (f *fake) setSignedIn(p string) {
	f.mu.Lock()
	f.signedIn[p] = true
	f.mu.Unlock()
}

// pendingUntilCancel は ctx が終わるか finish が呼ばれるまで続くログイン。
func pendingUntilCancel(code harness.CodeSubmitter) (func(ctx context.Context, _ string) (harness.SigninBeginResult, error), func(harness.SigninOutcome)) {
	finishCh := make(chan harness.SigninOutcome, 1)
	begin := func(ctx context.Context, _ string) (harness.SigninBeginResult, error) {
		done := make(chan harness.SigninOutcome, 1)
		go func() {
			select {
			case <-ctx.Done():
				done <- harness.SigninOutcome{Kind: harness.SigninCancelled}
			case o := <-finishCh:
				done <- o
			}
		}()
		return harness.SigninBeginResult{Pending: &harness.Pending{
			Response: protocol.AiSigninBeginResponse{AuthURL: "https://example.com/auth", ExpiresIn: 600},
			Done:     done, Code: code,
		}}, nil
	}
	return begin, func(o harness.SigninOutcome) { finishCh <- o }
}

func setup(t *testing.T) (*harness.Service, *fake, *dispatchtest.Recorder) {
	dc, rec := dispatchtest.Setup(t)
	f := &fake{signedIn: map[string]bool{}}
	s := harness.NewService(dc, f)
	t.Cleanup(s.Close)
	return s, f, rec
}

func str(s string) *string { return &s }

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
	s, _, rec := setup(t)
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
}

func TestSigninBeginCompletesAndBroadcasts(t *testing.T) {
	s, f, rec := setup(t)
	begin, finish := pendingUntilCancel(nil)
	f.begin = begin
	r := call(t, s, rec, "ai.signin.begin", protocol.AiSigninBegin{Harness: protocol.HarnessKindPi, Provider: str("google")})
	if b := dispatchtest.Decode[protocol.AiSigninBeginResponse](t, r); b.AuthURL != "https://example.com/auth" {
		t.Fatal(b)
	}
	f.setSignedIn("google")
	finish(harness.SigninOutcome{Kind: harness.SigninCompleted})
	envs := rec.WaitFor(t, 5*time.Second, func([]protocol.Envelope) bool { return len(rec.OfType("ai.signin.status")) == 1 })
	ev := rec.OfType("ai.signin.status")[0]
	if ev.Seq == nil || ev.Ref != nil {
		t.Fatal("status change should be a journaled event", dispatchtest.Describe(envs))
	}
	if st := dispatchtest.Decode[protocol.AiSigninStatusResponse](t, ev); !st.Statuses[0].SignedIn {
		t.Fatal(st)
	}
}

func TestSigninBeginExpiredSendsErrorEvent(t *testing.T) {
	s, f, rec := setup(t)
	begin, finish := pendingUntilCancel(nil)
	f.begin = begin
	call(t, s, rec, "ai.signin.begin", protocol.AiSigninBegin{Harness: protocol.HarnessKindPi, Provider: str("google")})
	finish(harness.SigninOutcome{Kind: harness.SigninExpired})
	rec.WaitFor(t, 5*time.Second, func([]protocol.Envelope) bool { return len(rec.OfType("ai.signin.status")) == 1 })
	if ev := rec.OfType("ai.signin.status")[0]; errCode(ev) != protocol.ErrorCodeInvalidParam {
		t.Fatal(ev)
	}
}

func TestSigninBeginAlreadySignedIn(t *testing.T) {
	s, f, rec := setup(t)
	f.setSignedIn("google")
	f.begin = func(context.Context, string) (harness.SigninBeginResult, error) {
		return harness.SigninBeginResult{AlreadySignedIn: true}, nil
	}
	r := call(t, s, rec, "ai.signin.begin", protocol.AiSigninBegin{Harness: protocol.HarnessKindPi, Provider: str("google")})
	if st := dispatchtest.Decode[protocol.AiSigninStatusResponse](t, r); !st.Statuses[0].SignedIn {
		t.Fatal(st)
	}
	if len(rec.OfType("ai.signin.status")) != 1 { // 状態の配信も 1 件
		t.Fatal(dispatchtest.Describe(rec.Sent()))
	}
}

func TestSigninBeginErrorIsSafe(t *testing.T) {
	s, f, rec := setup(t)
	f.begin = func(context.Context, string) (harness.SigninBeginResult, error) {
		return harness.SigninBeginResult{}, &harness.Error{Kind: harness.KindCommandFailed, Msg: "stderr: sk-secret"}
	}
	r := call(t, s, rec, "ai.signin.begin", protocol.AiSigninBegin{Harness: protocol.HarnessKindPi, Provider: str("google")})
	if errCode(r) != protocol.ErrorCodeHarnessUnavailable || r.Error.Message != "ハーネスの認証コマンドが失敗しました" {
		t.Fatal(r.Error)
	}
}

func TestNewSigninSupersedesOlder(t *testing.T) {
	s, f, rec := setup(t)
	started := make(chan struct{})
	f.begin = func(ctx context.Context, _ string) (harness.SigninBeginResult, error) {
		close(started)
		<-ctx.Done()
		return harness.SigninBeginResult{}, ctx.Err()
	}
	first := dispatchtest.Req("ai.signin.begin", protocol.AiSigninBegin{Harness: protocol.HarnessKindPi, Provider: str("google")})
	go s.Handle(context.Background(), first)
	<-started
	begin, _ := pendingUntilCancel(nil)
	f.begin = begin
	call(t, s, rec, "ai.signin.begin", protocol.AiSigninBegin{Harness: protocol.HarnessKindPi, Provider: str("google")})
	rec.WaitFor(t, 5*time.Second, func([]protocol.Envelope) bool { _, ok := rec.Reply(first.ID); return ok })
	if r, _ := rec.Reply(first.ID); errCode(r) != protocol.ErrorCodeHarnessUnavailable || r.Error.Message != "別のサインイン処理により中断されました" {
		t.Fatal(r)
	}
}

func TestTokenWithCodeCompletesPendingSignin(t *testing.T) {
	s, f, rec := setup(t)
	var finish func(harness.SigninOutcome)
	got := make(chan string, 1)
	code := func(_ context.Context, c string) error {
		got <- c
		f.setSignedIn("google")
		finish(harness.SigninOutcome{Kind: harness.SigninCompleted})
		return nil
	}
	f.begin, finish = pendingUntilCancel(code)
	call(t, s, rec, "ai.signin.begin", protocol.AiSigninBegin{Harness: protocol.HarnessKindPi, Provider: str("google")})
	r := call(t, s, rec, "ai.signin.token", protocol.AiSigninToken{Harness: protocol.HarnessKindPi, Provider: str("google"), Token: " abc#def "})
	if c := <-got; c != "abc#def" {
		t.Fatal(c)
	}
	if st := dispatchtest.Decode[protocol.AiSigninStatusResponse](t, r); !st.Statuses[0].SignedIn {
		t.Fatal(r)
	}
	if len(f.tokens) != 0 {
		t.Fatal("code must not be saved as a token")
	}
	// 配信は token の側の 1 件だけ（watcher は引き取られたものを配信しない）
	time.Sleep(100 * time.Millisecond)
	n := 0
	for _, e := range rec.OfType("ai.signin.status") {
		if e.Ref == nil {
			n++
		}
	}
	if n != 1 {
		t.Fatal(dispatchtest.Describe(rec.Sent()))
	}
}

func TestTokenCodeWithoutPendingIsRejected(t *testing.T) {
	s, f, rec := setup(t)
	r := call(t, s, rec, "ai.signin.token", protocol.AiSigninToken{Harness: protocol.HarnessKindPi, Provider: str("google"), Token: "abc#def"})
	if errCode(r) != protocol.ErrorCodeInvalidParam || len(f.tokens) != 0 {
		t.Fatal(r)
	}
}

func TestTokenCancelsPendingAndSaves(t *testing.T) {
	s, f, rec := setup(t)
	f.begin, _ = pendingUntilCancel(nil)
	call(t, s, rec, "ai.signin.begin", protocol.AiSigninBegin{Harness: protocol.HarnessKindPi, Provider: str("google")})
	r := call(t, s, rec, "ai.signin.token", protocol.AiSigninToken{Harness: protocol.HarnessKindPi, Provider: str("google"), Token: " sk-key "})
	if st := dispatchtest.Decode[protocol.AiSigninStatusResponse](t, r); !st.Statuses[0].SignedIn {
		t.Fatal(r)
	}
	if len(f.tokens) != 1 || f.tokens[0] != "google= sk-key " {
		t.Fatal(f.tokens)
	}
	for _, bad := range []protocol.AiSigninToken{
		{Harness: protocol.HarnessKindPi, Provider: nil, Token: "sk"},
		{Harness: protocol.HarnessKindPi, Provider: str("../x"), Token: "sk"},
		{Harness: protocol.HarnessKindPi, Provider: str("google"), Token: "  "},
	} {
		if r := call(t, s, rec, "ai.signin.token", bad); errCode(r) != protocol.ErrorCodeInvalidParam {
			t.Fatal(bad, r)
		}
	}
}

func TestSigninStatusRequest(t *testing.T) {
	s, f, rec := setup(t)
	r := call(t, s, rec, "ai.signin.status", nil)
	if st := dispatchtest.Decode[protocol.AiSigninStatusResponse](t, r); len(st.Statuses) != 1 || *st.Statuses[0].Provider != "google" {
		t.Fatal(st)
	}
	f.mu.Lock()
	f.statusErr = errors.New("boom")
	f.mu.Unlock()
	r = call(t, s, rec, "ai.signin.status", map[string]any{})
	st := dispatchtest.Decode[protocol.AiSigninStatusResponse](t, r)
	if len(st.Statuses) != 1 || st.Statuses[0].Provider != nil || st.Statuses[0].SignedIn {
		t.Fatal(st)
	}
	if r := call(t, s, rec, "ai.signin.status", []int{1}); errCode(r) != protocol.ErrorCodeInvalidParam {
		t.Fatal(r)
	}
}
