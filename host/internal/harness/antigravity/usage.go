package antigravity

import (
	"context"
	"encoding/json/v2"
	"os/exec"
	"strings"
	"time"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

type agyUsageOutput struct {
	Status  string `json:"status"`
	Error   string `json:"error"`
	Command *struct {
		Name string `json:"name"`
		Data *struct {
			Groups []struct {
				Name    string `json:"name"`
				Buckets []struct {
					ID                string   `json:"id"`
					Name              string   `json:"name"`
					Window            string   `json:"window"`
					RemainingFraction *float64 `json:"remaining_fraction"`
					ResetTime         string   `json:"reset_time"`
				} `json:"buckets"`
			} `json:"groups"`
		} `json:"data"`
	} `json:"command"`
}

// Usage は `agy usage --json` で Antigravity のクォータ残量を取得する。
// 未ログインなら空を返す。
func (a *Antigravity) Usage(ctx context.Context) ([]protocol.AiProviderUsage, error) {
	bin, err := harness.ResolveBinary(a.Command)
	if err != nil {
		return nil, err
	}
	now := time.Now().UTC().Format(time.RFC3339)
	cmdCtx, cancel := context.WithTimeout(ctx, a.modelsTimeout())
	defer cancel()
	out, runErr := exec.CommandContext(cmdCtx, bin, append([]string{"usage", "--json"}, a.ExtraArgs...)...).CombinedOutput()
	if runErr != nil {
		if looksUnauthenticated(string(out)) {
			return []protocol.AiProviderUsage{}, nil
		}
		// ログイン状態を確認し、未ログインなら空を返す
		if ms, merr := a.Models(ctx); merr != nil || len(ms) == 0 {
			return []protocol.AiProviderUsage{}, nil
		}
		msg := "Antigravity の使用量を取得できませんでした"
		return []protocol.AiProviderUsage{{
			Harness:    protocol.HarnessKindAntigravity,
			ProviderID: providerID,
			Name:       "Google",
			KeyStatus:  protocol.AiKeyStatusOAuth,
			Status:     protocol.AiUsageStatusError,
			Windows:    []protocol.AiUsageWindow{},
			FetchedAt:  now,
			Error:      &msg,
		}}, nil
	}

	var parsed agyUsageOutput
	if err := json.Unmarshal(out, &parsed, json.RejectUnknownMembers(false)); err != nil {
		msg := "Antigravity の使用量の出力を解釈できませんでした"
		return []protocol.AiProviderUsage{{
			Harness:    protocol.HarnessKindAntigravity,
			ProviderID: providerID,
			Name:       "Google",
			KeyStatus:  protocol.AiKeyStatusOAuth,
			Status:     protocol.AiUsageStatusError,
			Windows:    []protocol.AiUsageWindow{},
			FetchedAt:  now,
			Error:      &msg,
		}}, nil
	}
	if parsed.Status != "" && !strings.EqualFold(parsed.Status, "SUCCESS") {
		if looksUnauthenticated(parsed.Error) {
			return []protocol.AiProviderUsage{}, nil
		}
		msg := "Antigravity の使用量を取得できませんでした"
		return []protocol.AiProviderUsage{{
			Harness:    protocol.HarnessKindAntigravity,
			ProviderID: providerID,
			Name:       "Google",
			KeyStatus:  protocol.AiKeyStatusOAuth,
			Status:     protocol.AiUsageStatusError,
			Windows:    []protocol.AiUsageWindow{},
			FetchedAt:  now,
			Error:      &msg,
		}}, nil
	}

	windows := []protocol.AiUsageWindow{}
	if parsed.Command != nil && parsed.Command.Data != nil {
		for _, g := range parsed.Command.Data.Groups {
			group := harness.StringPtr(g.Name)
			for _, b := range g.Buckets {
				label := strings.TrimSpace(b.Name)
				if label == "" {
					label = b.Window
				}
				if label == "" {
					label = b.ID
				}
				w := protocol.AiUsageWindow{
					ID:       b.ID,
					Label:    label,
					Group:    group,
					ResetsAt: harness.FormatResetTime(b.ResetTime),
				}
				if b.RemainingFraction != nil {
					rem := harness.RoundPercent(*b.RemainingFraction * 100)
					used := harness.RoundPercent(100 - rem)
					w.RemainingPercent = harness.FloatPtr(rem)
					w.UsedPercent = harness.FloatPtr(used)
					w.LimitReached = *b.RemainingFraction <= 0
				}
				windows = append(windows, w)
			}
		}
	}
	return []protocol.AiProviderUsage{{
		Harness:    protocol.HarnessKindAntigravity,
		ProviderID: providerID,
		Name:       "Google",
		KeyStatus:  protocol.AiKeyStatusOAuth,
		Status:     protocol.AiUsageStatusOK,
		Windows:    windows,
		FetchedAt:  now,
	}}, nil
}

func looksUnauthenticated(s string) bool {
	lower := strings.ToLower(s)
	for _, kw := range []string{"not logged in", "not authenticated", "unauthenticated", "please login", "run `agy login`", "no credentials"} {
		if strings.Contains(lower, kw) {
			return true
		}
	}
	return false
}
