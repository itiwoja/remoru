package pi

import (
	"context"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"testing"

	"github.com/itiwoja/remoru/internal/protocol"
)

func TestUsageAllSupportedProviders(t *testing.T) {
	// 環境変数の影響を消す
	for _, b := range builtinProviders {
		for _, envName := range b.env {
			t.Setenv(envName, "")
		}
	}

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/api/oauth/usage":
			if r.Header.Get("Authorization") != "Bearer ant-oauth" {
				w.WriteHeader(http.StatusUnauthorized)
				return
			}
			_, _ = w.Write([]byte(`{"five_hour":{"utilization":25,"resets_at":"2026-12-14T10:00:00Z"}}`))
		case "/backend-api/wham/usage":
			if r.Header.Get("Authorization") != "Bearer codex-access" || r.Header.Get("ChatGPT-Account-Id") != "acct-1" {
				w.WriteHeader(http.StatusUnauthorized)
				return
			}
			_, _ = w.Write([]byte(`{"plan_type":"plus","rate_limit":{"limit_reached":false,"primary_window":{"used_percent":12,"limit_window_seconds":18000,"reset_at":1797250000},"secondary_window":{"used_percent":45,"limit_window_seconds":604800,"reset_at":1797850000}}}`))
		case "/copilot_internal/user":
			if r.Header.Get("Authorization") != "Bearer ghu-refresh" {
				w.WriteHeader(http.StatusUnauthorized)
				return
			}
			_, _ = w.Write([]byte(`{"copilot_plan":"copilot_individual","quota_reset_date_utc":"2026-12-31T00:00:00Z","quota_snapshots":{"premium_interactions":{"entitlement":300,"remaining":240,"percent_remaining":80,"unlimited":false},"chat":{"unlimited":true}}}`))
		case "/zen/go/v1/usage":
			if r.Header.Get("Authorization") != "Bearer oc-go-key" {
				w.WriteHeader(http.StatusUnauthorized)
				return
			}
			_, _ = w.Write([]byte(`{"usage":{"rolling":{"status":"ok","percent":5,"resetsAt":"2026-12-14T09:17:55.000Z"},"weekly":{"status":"ok","percent":20,"resetsAt":"2026-12-21T00:00:00.000Z"},"monthly":{"status":"rate-limited","percent":100,"resetsAt":"2026-12-28T10:45:48.000Z"}}}`))
		case "/api/v1/key":
			_, _ = w.Write([]byte(`{"data":{"limit":25,"limit_remaining":18.5,"limit_reset":"monthly","usage":6.5,"usage_daily":1.2,"usage_weekly":3.4,"usage_monthly":6.5}}`))
		case "/user/balance":
			_, _ = w.Write([]byte(`{"is_available":true,"balance_infos":[{"currency":"USD","total_balance":"12.34"}]}`))
		case "/v1/users/me/balance":
			_, _ = w.Write([]byte(`{"code":0,"status":true,"data":{"available_balance":49.5}}`))
		case "/api/monitor/usage/quota/limit":
			_, _ = w.Write([]byte(`{"code":200,"data":{"level":"lite","limits":[{"type":"TOKENS_LIMIT","unit":3,"percentage":16,"nextResetTime":1797250000000},{"type":"TOKENS_LIMIT","unit":6,"percentage":4,"nextResetTime":1797850000000}]}}`))
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	dir := t.TempDir()
	authJSON := `{
		"anthropic": {"type": "oauth", "access": "ant-oauth"},
		"openai": {"type": "api_key", "key": "sk-openai"},
		"openrouter": {"type": "api_key", "key": "sk-or"},
		"opencode-go": {"type": "api_key", "key": "oc-go-key"},
		"deepseek": {"type": "api_key", "key": "sk-ds"},
		"moonshotai": {"type": "api_key", "key": "sk-ms"},
		"zai": {"type": "api_key", "key": "sk-zai"},
		"groq": {"type": "api_key", "key": "!echo secret-cmd"},
		"openai-codex": {"type": "oauth", "access": "codex-access", "accountId": "acct-1"},
		"github-copilot": {"type": "oauth", "access": "short-tok", "refresh": "ghu-refresh"}
	}`
	if err := os.WriteFile(filepath.Join(dir, "auth.json"), []byte(authJSON), 0o600); err != nil {
		t.Fatal(err)
	}
	modelsJSON := `{"providers":{"local":{"name":"Local LLM","baseUrl":"http://localhost:11434/v1","api":"openai-completions","apiKey":"local-key","models":[{"id":"llama3"}]}}}`
	if err := os.WriteFile(filepath.Join(dir, "models.json"), []byte(modelsJSON), 0o600); err != nil {
		t.Fatal(err)
	}

	p := &Pi{
		AgentDir:   dir,
		HTTPClient: srv.Client(),
		UsageBaseURLs: map[string]string{
			"anthropic":      srv.URL,
			"openai-codex":   srv.URL,
			"github-copilot": srv.URL,
			"opencode-go":    srv.URL,
			"openrouter":     srv.URL,
			"deepseek":       srv.URL,
			"moonshotai":     srv.URL,
			"zai":            srv.URL,
		},
	}

	got, err := p.Usage(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	byID := map[string]protocol.AiProviderUsage{}
	for _, u := range got {
		byID[u.ProviderID] = u
	}

	// Anthropic OAuth
	if u := byID["anthropic"]; u.Status != protocol.AiUsageStatusOK || len(u.Windows) != 1 || *u.Windows[0].UsedPercent != 25 {
		t.Fatalf("anthropic: %+v", u)
	}
	// OpenAI API key -> unsupported
	if u := byID["openai"]; u.Status != protocol.AiUsageStatusUnsupported {
		t.Fatalf("openai: %+v", u)
	}
	// `!command` key -> unsupported (コマンド実行しない)
	if u := byID["groq"]; u.Status != protocol.AiUsageStatusUnsupported {
		t.Fatalf("groq: %+v", u)
	}
	// Custom -> unsupported
	if u := byID["local"]; u.Status != protocol.AiUsageStatusUnsupported || u.Name != "Local LLM" {
		t.Fatalf("local: %+v", u)
	}
	// OpenCode Go
	if u := byID["opencode-go"]; u.Status != protocol.AiUsageStatusOK || len(u.Windows) != 3 || !u.Windows[2].LimitReached || *u.Windows[2].UsedPercent != 100 {
		t.Fatalf("opencode-go: %+v", u)
	}
	// OpenAI Codex
	if u := byID["openai-codex"]; u.Status != protocol.AiUsageStatusOK || u.Plan == nil || *u.Plan != "plus" || len(u.Windows) != 2 || u.Windows[0].Label != "5-hour limit" || u.Windows[1].Label != "Weekly limit" {
		t.Fatalf("openai-codex: %+v", u)
	}
	// GitHub Copilot
	if u := byID["github-copilot"]; u.Status != protocol.AiUsageStatusOK || u.Plan == nil || *u.Plan != "copilot_individual" || len(u.Windows) != 1 || *u.Windows[0].Remaining != 240 || *u.Windows[0].UsedPercent != 20 {
		t.Fatalf("github-copilot: %+v", u)
	}
	// OpenRouter
	if u := byID["openrouter"]; u.Status != protocol.AiUsageStatusOK || u.Balance == nil || *u.Balance.Remaining != 18.5 || *u.Balance.UsedDaily != 1.2 || *u.Balance.ResetPeriod != "monthly" {
		t.Fatalf("openrouter: %+v", u)
	}
	// DeepSeek
	if u := byID["deepseek"]; u.Status != protocol.AiUsageStatusOK || u.Balance == nil || u.Balance.Currency != "USD" || *u.Balance.Remaining != 12.34 {
		t.Fatalf("deepseek: %+v", u)
	}
	// Moonshot AI
	if u := byID["moonshotai"]; u.Status != protocol.AiUsageStatusOK || u.Balance == nil || *u.Balance.Remaining != 49.5 {
		t.Fatalf("moonshotai: %+v", u)
	}
	// ZAI
	if u := byID["zai"]; u.Status != protocol.AiUsageStatusOK || u.Plan == nil || *u.Plan != "lite" || len(u.Windows) != 2 || u.Windows[0].ID != "5h" || *u.Windows[0].UsedPercent != 16 {
		t.Fatalf("zai: %+v", u)
	}
}
