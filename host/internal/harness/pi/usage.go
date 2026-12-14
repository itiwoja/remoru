package pi

import (
	"context"
	"errors"
	"fmt"
	"math"
	"os"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

const (
	defaultCodexUsageBaseURL      = "https://chatgpt.com"
	defaultCopilotUsageBaseURL    = "https://api.github.com"
	defaultOpenCodeGoUsageBaseURL = "https://opencode.ai"
	defaultOpenRouterUsageBaseURL = "https://openrouter.ai"
	defaultDeepSeekUsageBaseURL   = "https://api.deepseek.com"
	defaultMoonshotUsageBaseURL   = "https://api.moonshot.ai"
	defaultZAIUsageBaseURL        = "https://api.z.ai"
)

var knownOAuthNames = map[string]string{
	"openai-codex":   "OpenAI Codex",
	"github-copilot": "GitHub Copilot",
	"anthropic":      "Anthropic",
}

type registeredProvider struct {
	id        string
	name      string
	keyStatus protocol.AiKeyStatus
	custom    bool
	apiKey    string
	access    string
	refresh   string
	accountID string
}

// Usage は Pi に登録されているプロバイダー（auth.json・models.json・環境変数）の使用量を取得する。
func (p *Pi) Usage(ctx context.Context) ([]protocol.AiProviderUsage, error) {
	list, err := p.registeredProviders()
	if err != nil {
		return nil, err
	}
	if len(list) == 0 {
		return []protocol.AiProviderUsage{}, nil
	}
	out := make([]protocol.AiProviderUsage, len(list))
	var wg sync.WaitGroup
	for i, rp := range list {
		wg.Go(func() {
			out[i] = p.fetchProviderUsage(ctx, rp)
		})
	}
	wg.Wait()
	return out, nil
}

func (p *Pi) registeredProviders() ([]registeredProvider, error) {
	configMu.Lock()
	defer configMu.Unlock()
	_, _, auth, _, providers, err := p.readConfig()
	if err != nil {
		return nil, err
	}
	var out []registeredProvider
	seen := map[string]bool{}

	for _, b := range builtinProviders {
		seen[b.id] = true
		rp, ok := buildAuthProvider(b.id, b.name, auth)
		if !ok {
			for _, envName := range b.env {
				if v := strings.TrimSpace(os.Getenv(envName)); v != "" {
					rp = registeredProvider{
						id:        b.id,
						name:      b.name,
						keyStatus: protocol.AiKeyStatusEnv,
						apiKey:    v,
					}
					ok = true
					break
				}
			}
		}
		if ok {
			out = append(out, rp)
		}
	}

	for _, m := range auth {
		if seen[m.name] {
			continue
		}
		if _, isCustom := providers.getObject(m.name); isCustom {
			continue
		}
		seen[m.name] = true
		name := knownOAuthNames[m.name]
		if name == "" {
			name = m.name
		}
		if rp, ok := buildAuthProvider(m.name, name, auth); ok {
			out = append(out, rp)
		}
	}

	for _, m := range providers {
		if _, builtin := findBuiltin(m.name); builtin {
			continue
		}
		entry, ok := providers.getObject(m.name)
		if !ok {
			continue
		}
		name := entry.getString("name")
		if name == "" {
			name = m.name
		}
		st := authStatus(auth, m.name)
		if entry.getString("apiKey") != "" {
			st = protocol.AiKeyStatusAPIKey
		}
		if st == protocol.AiKeyStatusNone {
			continue
		}
		out = append(out, registeredProvider{
			id:        m.name,
			name:      name,
			keyStatus: st,
			custom:    true,
		})
	}
	return out, nil
}

func buildAuthProvider(id, name string, auth object) (registeredProvider, bool) {
	entry, ok := auth.getObject(id)
	if !ok {
		return registeredProvider{}, false
	}
	switch entry.getString("type") {
	case "api_key":
		key := strings.TrimSpace(entry.getString("key"))
		return registeredProvider{
			id:        id,
			name:      name,
			keyStatus: protocol.AiKeyStatusAPIKey,
			apiKey:    key,
		}, true
	case "oauth":
		return registeredProvider{
			id:        id,
			name:      name,
			keyStatus: protocol.AiKeyStatusOAuth,
			access:    strings.TrimSpace(entry.getString("access")),
			refresh:   strings.TrimSpace(entry.getString("refresh")),
			accountID: strings.TrimSpace(entry.getString("accountId")),
		}, true
	}
	return registeredProvider{}, false
}

func (p *Pi) usageBaseURL(providerID, def string) string {
	if p.UsageBaseURLs != nil {
		if u := strings.TrimSpace(p.UsageBaseURLs[providerID]); u != "" {
			return strings.TrimRight(u, "/")
		}
	}
	return strings.TrimRight(def, "/")
}

func (p *Pi) fetchProviderUsage(ctx context.Context, rp registeredProvider) protocol.AiProviderUsage {
	now := time.Now().UTC().Format(time.RFC3339)
	base := protocol.AiProviderUsage{
		Harness:    protocol.HarnessKindPi,
		ProviderID: rp.id,
		Name:       rp.name,
		KeyStatus:  rp.keyStatus,
		Status:     protocol.AiUsageStatusUnsupported,
		Windows:    []protocol.AiUsageWindow{},
		FetchedAt:  now,
	}
	if rp.custom {
		return base
	}
	// Pi の `!command` 形式のキーは実行せず非対応として扱う
	if strings.HasPrefix(rp.apiKey, "!") {
		return base
	}

	var (
		plan    *string
		windows []protocol.AiUsageWindow
		balance *protocol.AiUsageBalance
		err     error
		handled bool
	)

	switch rp.id {
	case "anthropic":
		if rp.keyStatus == protocol.AiKeyStatusOAuth && rp.access != "" {
			handled = true
			windows, balance, err = harness.FetchAnthropicOAuthUsage(
				ctx, p.HTTPClient, p.usageBaseURL("anthropic", harness.DefaultAnthropicUsageBaseURL), rp.access,
			)
		}
	case "openai-codex":
		if rp.keyStatus == protocol.AiKeyStatusOAuth && rp.access != "" {
			handled = true
			plan, windows, err = p.fetchCodexUsage(ctx, rp.access, rp.accountID)
		}
	case "github-copilot":
		tok := rp.refresh
		if tok == "" {
			tok = rp.access
		}
		if rp.keyStatus == protocol.AiKeyStatusOAuth && tok != "" {
			handled = true
			plan, windows, err = p.fetchCopilotUsage(ctx, tok)
		}
	case "opencode-go":
		if rp.apiKey != "" {
			handled = true
			windows, err = p.fetchOpenCodeGoUsage(ctx, rp.apiKey)
		}
	case "openrouter":
		if rp.apiKey != "" {
			handled = true
			balance, err = p.fetchOpenRouterUsage(ctx, rp.apiKey)
		}
	case "deepseek":
		if rp.apiKey != "" {
			handled = true
			balance, err = p.fetchDeepSeekUsage(ctx, rp.apiKey)
		}
	case "moonshotai":
		if rp.apiKey != "" {
			handled = true
			balance, err = p.fetchMoonshotUsage(ctx, rp.apiKey)
		}
	case "zai":
		if rp.apiKey != "" {
			handled = true
			plan, windows, err = p.fetchZAIUsage(ctx, rp.apiKey)
		}
	}

	if !handled {
		return base
	}
	if err != nil {
		msg := err.Error()
		if errors.Is(err, context.Canceled) {
			msg = "取得が中断されました"
		}
		base.Status = protocol.AiUsageStatusError
		base.Error = &msg
		return base
	}
	if windows == nil {
		windows = []protocol.AiUsageWindow{}
	}
	base.Status = protocol.AiUsageStatusOK
	base.Plan = plan
	base.Windows = windows
	base.Balance = balance
	return base
}

type codexWindow struct {
	UsedPercent        *float64 `json:"used_percent"`
	LimitWindowSeconds int64    `json:"limit_window_seconds"`
	ResetAt            int64    `json:"reset_at"`
}

type codexUsageResponse struct {
	PlanType  string `json:"plan_type"`
	RateLimit *struct {
		LimitReached    bool         `json:"limit_reached"`
		PrimaryWindow   *codexWindow `json:"primary_window"`
		SecondaryWindow *codexWindow `json:"secondary_window"`
	} `json:"rate_limit"`
}

func (p *Pi) fetchCodexUsage(ctx context.Context, token, accountID string) (*string, []protocol.AiUsageWindow, error) {
	url := p.usageBaseURL("openai-codex", defaultCodexUsageBaseURL) + "/backend-api/wham/usage"
	headers := map[string]string{
		"Authorization": "Bearer " + token,
	}
	if accountID != "" {
		headers["ChatGPT-Account-Id"] = accountID
	}
	var res codexUsageResponse
	if err := harness.FetchUsageJSON(ctx, p.HTTPClient, url, headers, &res); err != nil {
		return nil, nil, err
	}
	windows := []protocol.AiUsageWindow{}
	if res.RateLimit != nil {
		add := func(id, fallbackLabel string, w *codexWindow) {
			if w == nil || w.UsedPercent == nil {
				return
			}
			used := harness.RoundPercent(*w.UsedPercent)
			rem := harness.RoundPercent(100 - used)
			label := codexWindowLabel(w.LimitWindowSeconds, fallbackLabel)
			windows = append(windows, protocol.AiUsageWindow{
				ID:               id,
				Label:            label,
				UsedPercent:      harness.FloatPtr(used),
				RemainingPercent: harness.FloatPtr(rem),
				ResetsAt:         harness.FormatResetUnix(w.ResetAt),
				LimitReached:     res.RateLimit.LimitReached || used >= 100,
			})
		}
		add("primary", "Primary limit", res.RateLimit.PrimaryWindow)
		add("secondary", "Secondary limit", res.RateLimit.SecondaryWindow)
	}
	return harness.StringPtr(res.PlanType), windows, nil
}

func codexWindowLabel(sec int64, fallback string) string {
	switch {
	case sec <= 0:
		return fallback
	case sec%86400 == 0:
		d := sec / 86400
		if d == 7 {
			return "Weekly limit"
		}
		return fmt.Sprintf("%d-day limit", d)
	case sec%3600 == 0:
		return fmt.Sprintf("%d-hour limit", sec/3600)
	default:
		return fallback
	}
}

type copilotQuotaSnapshot struct {
	Entitlement      *float64 `json:"entitlement"`
	Remaining        *float64 `json:"remaining"`
	PercentRemaining *float64 `json:"percent_remaining"`
	Unlimited        bool     `json:"unlimited"`
}

type copilotUserResponse struct {
	CopilotPlan       string                          `json:"copilot_plan"`
	QuotaResetDateUTC string                          `json:"quota_reset_date_utc"`
	QuotaSnapshots    map[string]copilotQuotaSnapshot `json:"quota_snapshots"`
}

func (p *Pi) fetchCopilotUsage(ctx context.Context, token string) (*string, []protocol.AiUsageWindow, error) {
	url := p.usageBaseURL("github-copilot", defaultCopilotUsageBaseURL) + "/copilot_internal/user"
	headers := map[string]string{
		"Authorization":        "Bearer " + token,
		"X-GitHub-Api-Version": "2022-11-28",
	}
	var res copilotUserResponse
	if err := harness.FetchUsageJSON(ctx, p.HTTPClient, url, headers, &res); err != nil {
		return nil, nil, err
	}
	resetsAt := harness.FormatResetTime(res.QuotaResetDateUTC)
	windows := []protocol.AiUsageWindow{}
	order := []struct {
		key   string
		label string
	}{
		{"premium_interactions", "Premium requests"},
		{"chat", "Chat"},
		{"completions", "Completions"},
	}
	for _, item := range order {
		snap, ok := res.QuotaSnapshots[item.key]
		if !ok || snap.Unlimited {
			continue
		}
		w := protocol.AiUsageWindow{
			ID:        item.key,
			Label:     item.label,
			ResetsAt:  resetsAt,
			Limit:     snap.Entitlement,
			Remaining: snap.Remaining,
		}
		if snap.PercentRemaining != nil {
			rem := harness.RoundPercent(*snap.PercentRemaining)
			used := harness.RoundPercent(100 - rem)
			w.RemainingPercent = harness.FloatPtr(rem)
			w.UsedPercent = harness.FloatPtr(used)
			w.LimitReached = rem <= 0
		} else if snap.Entitlement != nil && *snap.Entitlement > 0 && snap.Remaining != nil {
			rem := harness.RoundPercent((*snap.Remaining / *snap.Entitlement) * 100)
			used := harness.RoundPercent(100 - rem)
			w.RemainingPercent = harness.FloatPtr(rem)
			w.UsedPercent = harness.FloatPtr(used)
			w.LimitReached = *snap.Remaining <= 0
		}
		windows = append(windows, w)
	}
	return harness.StringPtr(res.CopilotPlan), windows, nil
}

type openCodeGoWindow struct {
	Status   string   `json:"status"`
	Percent  *float64 `json:"percent"`
	ResetsAt string   `json:"resetsAt"`
}

type openCodeGoUsageResponse struct {
	Usage *struct {
		Rolling *openCodeGoWindow `json:"rolling"`
		Weekly  *openCodeGoWindow `json:"weekly"`
		Monthly *openCodeGoWindow `json:"monthly"`
	} `json:"usage"`
}

func (p *Pi) fetchOpenCodeGoUsage(ctx context.Context, apiKey string) ([]protocol.AiUsageWindow, error) {
	url := p.usageBaseURL("opencode-go", defaultOpenCodeGoUsageBaseURL) + "/zen/go/v1/usage"
	var res openCodeGoUsageResponse
	err := harness.FetchUsageJSON(ctx, p.HTTPClient, url, map[string]string{
		"Authorization": "Bearer " + apiKey,
	}, &res)
	if err != nil {
		return nil, err
	}
	windows := []protocol.AiUsageWindow{}
	if res.Usage != nil {
		add := func(id, label string, w *openCodeGoWindow) {
			if w == nil || w.Percent == nil {
				return
			}
			used := harness.RoundPercent(*w.Percent)
			rem := harness.RoundPercent(100 - used)
			windows = append(windows, protocol.AiUsageWindow{
				ID:               id,
				Label:            label,
				UsedPercent:      harness.FloatPtr(used),
				RemainingPercent: harness.FloatPtr(rem),
				ResetsAt:         harness.FormatResetTime(w.ResetsAt),
				LimitReached:     strings.EqualFold(w.Status, "rate-limited") || used >= 100,
			})
		}
		add("rolling", "5-hour rolling", res.Usage.Rolling)
		add("weekly", "Weekly limit", res.Usage.Weekly)
		add("monthly", "Monthly limit", res.Usage.Monthly)
	}
	return windows, nil
}

type openRouterKeyData struct {
	Limit          *float64 `json:"limit"`
	LimitRemaining *float64 `json:"limit_remaining"`
	LimitReset     string   `json:"limit_reset"`
	Usage          *float64 `json:"usage"`
	UsageDaily     *float64 `json:"usage_daily"`
	UsageWeekly    *float64 `json:"usage_weekly"`
	UsageMonthly   *float64 `json:"usage_monthly"`
}

type openRouterKeyResponse struct {
	Data *openRouterKeyData `json:"data"`
	openRouterKeyData
}

func (p *Pi) fetchOpenRouterUsage(ctx context.Context, apiKey string) (*protocol.AiUsageBalance, error) {
	url := p.usageBaseURL("openrouter", defaultOpenRouterUsageBaseURL) + "/api/v1/key"
	var res openRouterKeyResponse
	err := harness.FetchUsageJSON(ctx, p.HTTPClient, url, map[string]string{
		"Authorization": "Bearer " + apiKey,
	}, &res)
	if err != nil {
		return nil, err
	}
	d := res.openRouterKeyData
	if res.Data != nil {
		d = *res.Data
	}
	return &protocol.AiUsageBalance{
		Currency:    "USD",
		Remaining:   d.LimitRemaining,
		Limit:       d.Limit,
		Used:        d.Usage,
		UsedDaily:   d.UsageDaily,
		UsedWeekly:  d.UsageWeekly,
		UsedMonthly: d.UsageMonthly,
		ResetPeriod: harness.StringPtr(d.LimitReset),
	}, nil
}

type deepSeekBalanceResponse struct {
	BalanceInfos []struct {
		Currency     string `json:"currency"`
		TotalBalance string `json:"total_balance"`
	} `json:"balance_infos"`
}

func (p *Pi) fetchDeepSeekUsage(ctx context.Context, apiKey string) (*protocol.AiUsageBalance, error) {
	url := p.usageBaseURL("deepseek", defaultDeepSeekUsageBaseURL) + "/user/balance"
	var res deepSeekBalanceResponse
	err := harness.FetchUsageJSON(ctx, p.HTTPClient, url, map[string]string{
		"Authorization": "Bearer " + apiKey,
	}, &res)
	if err != nil {
		return nil, err
	}
	if len(res.BalanceInfos) == 0 {
		return &protocol.AiUsageBalance{Currency: "USD"}, nil
	}
	info := res.BalanceInfos[0]
	bal := &protocol.AiUsageBalance{Currency: info.Currency}
	if bal.Currency == "" {
		bal.Currency = "USD"
	}
	if v, err := strconv.ParseFloat(strings.TrimSpace(info.TotalBalance), 64); err == nil && !math.IsNaN(v) {
		bal.Remaining = harness.FloatPtr(v)
	}
	return bal, nil
}

type moonshotBalanceResponse struct {
	Code   int  `json:"code"`
	Status bool `json:"status"`
	Data   *struct {
		AvailableBalance *float64 `json:"available_balance"`
	} `json:"data"`
}

func (p *Pi) fetchMoonshotUsage(ctx context.Context, apiKey string) (*protocol.AiUsageBalance, error) {
	url := p.usageBaseURL("moonshotai", defaultMoonshotUsageBaseURL) + "/v1/users/me/balance"
	var res moonshotBalanceResponse
	err := harness.FetchUsageJSON(ctx, p.HTTPClient, url, map[string]string{
		"Authorization": "Bearer " + apiKey,
	}, &res)
	if err != nil {
		return nil, err
	}
	bal := &protocol.AiUsageBalance{Currency: "USD"}
	if res.Data != nil {
		bal.Remaining = res.Data.AvailableBalance
	}
	return bal, nil
}

type zaiUsageResponse struct {
	Code int `json:"code"`
	Data *struct {
		Level  string `json:"level"`
		Limits []struct {
			Type          string   `json:"type"`
			Unit          int      `json:"unit"`
			Percentage    *float64 `json:"percentage"`
			NextResetTime int64    `json:"nextResetTime"`
		} `json:"limits"`
	} `json:"data"`
}

func (p *Pi) fetchZAIUsage(ctx context.Context, apiKey string) (*string, []protocol.AiUsageWindow, error) {
	url := p.usageBaseURL("zai", defaultZAIUsageBaseURL) + "/api/monitor/usage/quota/limit"
	var res zaiUsageResponse
	err := harness.FetchUsageJSON(ctx, p.HTTPClient, url, map[string]string{
		"Authorization": "Bearer " + apiKey,
	}, &res)
	if err != nil {
		return nil, nil, err
	}
	windows := []protocol.AiUsageWindow{}
	var plan *string
	if res.Data != nil {
		plan = harness.StringPtr(res.Data.Level)
		for i, lim := range res.Data.Limits {
			if lim.Percentage == nil {
				continue
			}
			id, label := zaiWindowMeta(lim.Type, lim.Unit, i)
			used := harness.RoundPercent(*lim.Percentage)
			rem := harness.RoundPercent(100 - used)
			windows = append(windows, protocol.AiUsageWindow{
				ID:               id,
				Label:            label,
				UsedPercent:      harness.FloatPtr(used),
				RemainingPercent: harness.FloatPtr(rem),
				ResetsAt:         harness.FormatResetUnixMilli(lim.NextResetTime),
				LimitReached:     used >= 100,
			})
		}
	}
	return plan, windows, nil
}

func zaiWindowMeta(typ string, unit, idx int) (id, label string) {
	switch unit {
	case 3:
		return "5h", "5-hour quota"
	case 6:
		return "weekly", "Weekly quota"
	case 5:
		return "tools_monthly", "Monthly tool quota"
	default:
		if typ != "" {
			return fmt.Sprintf("%s_%d", strings.ToLower(typ), idx), typ
		}
		return fmt.Sprintf("limit_%d", idx), fmt.Sprintf("Limit %d", idx+1)
	}
}
