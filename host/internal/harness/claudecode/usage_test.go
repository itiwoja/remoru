package claudecode

import (
	"context"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"testing"

	"github.com/itiwoja/remoru/internal/protocol"
)

func writeFakeClaude(t *testing.T, script string) string {
	t.Helper()
	p := filepath.Join(t.TempDir(), "claude")
	if err := os.WriteFile(p, []byte("#!/bin/sh\n"+script+"\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	return p
}

func TestUsageOAuthOK(t *testing.T) {
	t.Setenv("ANTHROPIC_API_KEY", "")
	var gotAuth, gotBeta string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/oauth/usage" {
			http.NotFound(w, r)
			return
		}
		gotAuth = r.Header.Get("Authorization")
		gotBeta = r.Header.Get("anthropic-beta")
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{
			"five_hour":{"utilization":33.0,"resets_at":"2026-12-14T09:59:59.838917+00:00"},
			"seven_day":{"utilization":42.5,"resets_at":"2026-12-15T07:59:59+00:00"},
			"seven_day_sonnet":{"utilization":10.0,"resets_at":"2026-12-16T00:00:00Z"},
			"extra_usage":{"is_enabled":true,"monthly_limit":2000,"used_credits":350,"currency":"USD","decimal_places":2}
		}`))
	}))
	defer srv.Close()

	cfgDir := t.TempDir()
	if err := os.WriteFile(filepath.Join(cfgDir, ".credentials.json"), []byte(`{"claudeAiOauth":{"accessToken":"tok-secret","subscriptionType":"pro"}}`), 0o600); err != nil {
		t.Fatal(err)
	}
	c := &ClaudeCode{
		Command:      writeFakeClaude(t, `exit 0`),
		ConfigDir:    cfgDir,
		UsageBaseURL: srv.URL,
		HTTPClient:   srv.Client(),
	}
	got, err := c.Usage(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if gotAuth != "Bearer tok-secret" || gotBeta != "oauth-2025-04-20" {
		t.Fatalf("unexpected headers: auth=%q beta=%q", gotAuth, gotBeta)
	}
	if len(got) != 1 {
		t.Fatalf("expected 1 provider, got %d", len(got))
	}
	u := got[0]
	if u.Status != protocol.AiUsageStatusOK || u.Plan == nil || *u.Plan != "pro" {
		t.Fatalf("unexpected usage: %+v", u)
	}
	if len(u.Windows) != 3 {
		t.Fatalf("expected 3 windows, got %d", len(u.Windows))
	}
	if u.Windows[0].ID != "5h" || *u.Windows[0].UsedPercent != 33 || *u.Windows[0].RemainingPercent != 67 {
		t.Fatalf("unexpected 5h window: %+v", u.Windows[0])
	}
	if u.Balance == nil || u.Balance.Currency != "USD" || *u.Balance.Used != 3.5 || *u.Balance.Limit != 20 || *u.Balance.Remaining != 16.5 {
		t.Fatalf("unexpected extra balance: %+v", u.Balance)
	}
}

func TestUsageOAuthRateLimited(t *testing.T) {
	t.Setenv("ANTHROPIC_API_KEY", "")
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusTooManyRequests)
		_, _ = w.Write([]byte(`{"error":"tok-secret should never leak"}`))
	}))
	defer srv.Close()

	cfgDir := t.TempDir()
	if err := os.WriteFile(filepath.Join(cfgDir, ".credentials.json"), []byte(`{"claudeAiOauth":{"accessToken":"tok-secret"}}`), 0o600); err != nil {
		t.Fatal(err)
	}
	c := &ClaudeCode{
		Command:      writeFakeClaude(t, `exit 0`),
		ConfigDir:    cfgDir,
		UsageBaseURL: srv.URL,
		HTTPClient:   srv.Client(),
	}
	got, err := c.Usage(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 1 || got[0].Status != protocol.AiUsageStatusError || got[0].Error == nil {
		t.Fatalf("expected error status, got %+v", got)
	}
	if *got[0].Error == "" || *got[0].Error == "tok-secret should never leak" {
		t.Fatalf("unexpected error text: %q", *got[0].Error)
	}
}

func TestUsageAPIKeyEnvUnsupported(t *testing.T) {
	t.Setenv("ANTHROPIC_API_KEY", "sk-ant-env")
	c := &ClaudeCode{
		Command:   writeFakeClaude(t, `exit 0`),
		ConfigDir: t.TempDir(),
	}
	got, err := c.Usage(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 1 || got[0].Status != protocol.AiUsageStatusUnsupported || got[0].KeyStatus != protocol.AiKeyStatusEnv {
		t.Fatalf("expected unsupported env, got %+v", got)
	}
}

func TestUsageNotLoggedIn(t *testing.T) {
	t.Setenv("ANTHROPIC_API_KEY", "")
	c := &ClaudeCode{
		Command:   writeFakeClaude(t, `echo '{"loggedIn":false}'`),
		ConfigDir: t.TempDir(),
	}
	got, err := c.Usage(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 0 {
		t.Fatalf("expected empty when logged out, got %+v", got)
	}
}
