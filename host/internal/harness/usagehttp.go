package harness

import (
	"context"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"math"
	"net/http"
	"strings"
	"time"

	"github.com/itiwoja/remoru/internal/protocol"
)

const (
	// UsageHTTPTimeout は外部の使用量 API 呼び出しの既定タイムアウト。
	UsageHTTPTimeout = 10 * time.Second
	// usageMaxBodyBytes は外部の使用量 API の応答サイズ上限。
	usageMaxBodyBytes = 1 << 20
)

// DefaultAnthropicUsageBaseURL は Anthropic OAuth 使用量 API の既定のベース URL。
const DefaultAnthropicUsageBaseURL = "https://api.anthropic.com"

// UsageHTTPError は外部の使用量 API が失敗したときの安全なエラー（トークンや応答本文を含めない）。
type UsageHTTPError struct {
	StatusCode int
	Message    string
}

func (e *UsageHTTPError) Error() string { return e.Message }

// FetchUsageJSON は GET で外部の使用量 API を呼び、JSON を dst へ読む。
// エラー文言にはトークンや外部の応答本文を含めない。
func FetchUsageJSON(ctx context.Context, client *http.Client, url string, headers map[string]string, dst any) error {
	if client == nil {
		client = &http.Client{Timeout: UsageHTTPTimeout}
	}
	reqCtx, cancel := context.WithTimeout(ctx, UsageHTTPTimeout)
	defer cancel()
	req, err := http.NewRequestWithContext(reqCtx, http.MethodGet, url, nil)
	if err != nil {
		return &UsageHTTPError{Message: "使用量 API のリクエストを作成できませんでした"}
	}
	req.Header.Set("Accept", "application/json")
	for k, v := range headers {
		req.Header.Set(k, v)
	}
	resp, err := client.Do(req)
	if err != nil {
		if errors.Is(err, context.DeadlineExceeded) || errors.Is(reqCtx.Err(), context.DeadlineExceeded) {
			return &UsageHTTPError{Message: "使用量 API がタイムアウトしました"}
		}
		if errors.Is(err, context.Canceled) {
			return err
		}
		return &UsageHTTPError{Message: "使用量 API に接続できませんでした"}
	}
	defer resp.Body.Close()
	body, err := io.ReadAll(io.LimitReader(resp.Body, usageMaxBodyBytes))
	if err != nil {
		return &UsageHTTPError{StatusCode: resp.StatusCode, Message: "使用量 API の応答を読めませんでした"}
	}
	switch {
	case resp.StatusCode == http.StatusUnauthorized || resp.StatusCode == http.StatusForbidden:
		return &UsageHTTPError{StatusCode: resp.StatusCode, Message: "認証の期限が切れているか権限がありません。再ログインしてください"}
	case resp.StatusCode == http.StatusTooManyRequests:
		return &UsageHTTPError{StatusCode: resp.StatusCode, Message: "レート制限に達しました。しばらく待ってから再試行してください"}
	case resp.StatusCode >= 500:
		return &UsageHTTPError{StatusCode: resp.StatusCode, Message: fmt.Sprintf("プロバイダーのサーバーエラー（HTTP %d）", resp.StatusCode)}
	case resp.StatusCode < 200 || resp.StatusCode >= 300:
		return &UsageHTTPError{StatusCode: resp.StatusCode, Message: fmt.Sprintf("使用量を取得できませんでした（HTTP %d）", resp.StatusCode)}
	}
	if err := json.Unmarshal(body, dst, json.RejectUnknownMembers(false)); err != nil {
		return &UsageHTTPError{StatusCode: resp.StatusCode, Message: "使用量 API の応答を解釈できませんでした"}
	}
	return nil
}

// RoundPercent は 0〜100 の範囲に丸めた割合（小数第 1 位まで）を返す。
func RoundPercent(v float64) float64 {
	if math.IsNaN(v) || math.IsInf(v, 0) {
		return 0
	}
	if v < 0 {
		v = 0
	} else if v > 100 {
		v = 100
	}
	return math.Round(v*10) / 10
}

// FloatPtr は float64 のポインタを返す。
func FloatPtr(v float64) *float64 { return &v }

// StringPtr は空でない文字列のポインタを返す。空なら nil。
func StringPtr(s string) *string {
	s = strings.TrimSpace(s)
	if s == "" {
		return nil
	}
	return &s
}

// FormatResetTime は RFC3339 系の時刻文字列を UTC の RFC3339 にそろえる。解釈できなければ nil。
func FormatResetTime(s string) *string {
	s = strings.TrimSpace(s)
	if s == "" {
		return nil
	}
	for _, layout := range []string{time.RFC3339Nano, time.RFC3339} {
		if t, err := time.Parse(layout, s); err == nil {
			out := t.UTC().Format(time.RFC3339)
			return &out
		}
	}
	return nil
}

// FormatResetUnix は Unix 秒を UTC の RFC3339 に変換する。0 以下なら nil。
func FormatResetUnix(sec int64) *string {
	if sec <= 0 {
		return nil
	}
	out := time.Unix(sec, 0).UTC().Format(time.RFC3339)
	return &out
}

// FormatResetUnixMilli は Unix ミリ秒を UTC の RFC3339 に変換する。0 以下なら nil。
func FormatResetUnixMilli(ms int64) *string {
	if ms <= 0 {
		return nil
	}
	out := time.UnixMilli(ms).UTC().Format(time.RFC3339)
	return &out
}

type anthropicOAuthWindow struct {
	Utilization *float64 `json:"utilization"`
	ResetsAt    string   `json:"resets_at"`
}

type anthropicOAuthExtra struct {
	IsEnabled     bool     `json:"is_enabled"`
	MonthlyLimit  *float64 `json:"monthly_limit"`
	UsedCredits   *float64 `json:"used_credits"`
	Currency      string   `json:"currency"`
	DecimalPlaces *int     `json:"decimal_places"`
}

type anthropicOAuthUsageResponse struct {
	FiveHour       *anthropicOAuthWindow `json:"five_hour"`
	SevenDay       *anthropicOAuthWindow `json:"seven_day"`
	SevenDaySonnet *anthropicOAuthWindow `json:"seven_day_sonnet"`
	SevenDayOpus   *anthropicOAuthWindow `json:"seven_day_opus"`
	ExtraUsage     *anthropicOAuthExtra  `json:"extra_usage"`
}

// FetchAnthropicOAuthUsage は Anthropic の OAuth 使用量 API（`/api/oauth/usage`）から枠と追加クレジットを読む。
// Claude Code と Pi の Anthropic OAuth の両方から使う。
func FetchAnthropicOAuthUsage(ctx context.Context, client *http.Client, baseURL, token string) ([]protocol.AiUsageWindow, *protocol.AiUsageBalance, error) {
	if strings.TrimSpace(baseURL) == "" {
		baseURL = DefaultAnthropicUsageBaseURL
	}
	url := strings.TrimRight(baseURL, "/") + "/api/oauth/usage"
	var res anthropicOAuthUsageResponse
	err := FetchUsageJSON(ctx, client, url, map[string]string{
		"Authorization":  "Bearer " + token,
		"anthropic-beta": "oauth-2025-04-20",
	}, &res)
	if err != nil {
		return nil, nil, err
	}
	windows := []protocol.AiUsageWindow{}
	addWindow := func(id, label string, w *anthropicOAuthWindow) {
		if w == nil || w.Utilization == nil {
			return
		}
		used := RoundPercent(*w.Utilization)
		rem := RoundPercent(100 - used)
		windows = append(windows, protocol.AiUsageWindow{
			ID:               id,
			Label:            label,
			UsedPercent:      FloatPtr(used),
			RemainingPercent: FloatPtr(rem),
			ResetsAt:         FormatResetTime(w.ResetsAt),
			LimitReached:     used >= 100,
		})
	}
	addWindow("5h", "5-hour limit", res.FiveHour)
	addWindow("7d", "7-day limit", res.SevenDay)
	addWindow("7d_sonnet", "7-day limit (Sonnet)", res.SevenDaySonnet)
	addWindow("7d_opus", "7-day limit (Opus)", res.SevenDayOpus)

	var bal *protocol.AiUsageBalance
	if ex := res.ExtraUsage; ex != nil && ex.IsEnabled {
		scale := 1.0
		if ex.DecimalPlaces != nil && *ex.DecimalPlaces > 0 {
			scale = math.Pow10(*ex.DecimalPlaces)
		}
		cur := ex.Currency
		if cur == "" {
			cur = "USD"
		}
		b := &protocol.AiUsageBalance{Currency: cur}
		if ex.UsedCredits != nil {
			b.Used = FloatPtr(*ex.UsedCredits / scale)
		}
		if ex.MonthlyLimit != nil {
			b.Limit = FloatPtr(*ex.MonthlyLimit / scale)
			if b.Used != nil {
				rem := *b.Limit - *b.Used
				if rem < 0 {
					rem = 0
				}
				b.Remaining = FloatPtr(math.Round(rem*100) / 100)
			}
		}
		monthly := "monthly"
		b.ResetPeriod = &monthly
		bal = b
	}
	return windows, bal, nil
}
