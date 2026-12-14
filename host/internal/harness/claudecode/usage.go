package claudecode

import (
	"context"
	"encoding/json/v2"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

type credentialsFile struct {
	ClaudeAiOauth *struct {
		AccessToken      string `json:"accessToken"`
		SubscriptionType string `json:"subscriptionType"`
		ExpiresAt        int64  `json:"expiresAt"`
	} `json:"claudeAiOauth"`
}

// Usage は Claude Code の認証情報を使って Anthropic の使用量を取得する。
// 未ログインなら空、API キー認証なら unsupported を返す。
func (c *ClaudeCode) Usage(ctx context.Context) ([]protocol.AiProviderUsage, error) {
	if _, err := harness.ResolveBinary(c.Command); err != nil {
		return nil, err
	}
	now := time.Now().UTC().Format(time.RFC3339)
	if os.Getenv("ANTHROPIC_API_KEY") != "" {
		return []protocol.AiProviderUsage{{
			Harness:    protocol.HarnessKindClaudeCode,
			ProviderID: providerID,
			Name:       "Anthropic",
			KeyStatus:  protocol.AiKeyStatusEnv,
			Status:     protocol.AiUsageStatusUnsupported,
			Windows:    []protocol.AiUsageWindow{},
			FetchedAt:  now,
		}}, nil
	}

	cred, ok, err := c.readCredentials()
	if err != nil {
		msg := "Claude Code の認証情報を読めませんでした"
		return []protocol.AiProviderUsage{{
			Harness:    protocol.HarnessKindClaudeCode,
			ProviderID: providerID,
			Name:       "Anthropic",
			KeyStatus:  protocol.AiKeyStatusOAuth,
			Status:     protocol.AiUsageStatusError,
			Windows:    []protocol.AiUsageWindow{},
			FetchedAt:  now,
			Error:      &msg,
		}}, nil
	}
	if !ok || cred.ClaudeAiOauth == nil || strings.TrimSpace(cred.ClaudeAiOauth.AccessToken) == "" {
		// OAuth クレデンシャルが無い場合は、Console API キーでログインしているかだけ確認する
		st, err := c.authStatus(ctx)
		if err != nil || !st.LoggedIn {
			return []protocol.AiProviderUsage{}, nil
		}
		keyStatus := protocol.AiKeyStatusOAuth
		if strings.Contains(strings.ToLower(st.AuthMethod), "key") {
			keyStatus = protocol.AiKeyStatusAPIKey
		}
		return []protocol.AiProviderUsage{{
			Harness:    protocol.HarnessKindClaudeCode,
			ProviderID: providerID,
			Name:       "Anthropic",
			KeyStatus:  keyStatus,
			Status:     protocol.AiUsageStatusUnsupported,
			Windows:    []protocol.AiUsageWindow{},
			FetchedAt:  now,
		}}, nil
	}

	plan := harness.StringPtr(cred.ClaudeAiOauth.SubscriptionType)
	windows, bal, err := harness.FetchAnthropicOAuthUsage(ctx, c.HTTPClient, c.UsageBaseURL, cred.ClaudeAiOauth.AccessToken)
	if err != nil {
		if errors.Is(err, context.Canceled) {
			return nil, err
		}
		msg := err.Error()
		return []protocol.AiProviderUsage{{
			Harness:    protocol.HarnessKindClaudeCode,
			ProviderID: providerID,
			Name:       "Anthropic",
			KeyStatus:  protocol.AiKeyStatusOAuth,
			Status:     protocol.AiUsageStatusError,
			Plan:       plan,
			Windows:    []protocol.AiUsageWindow{},
			FetchedAt:  now,
			Error:      &msg,
		}}, nil
	}
	return []protocol.AiProviderUsage{{
		Harness:    protocol.HarnessKindClaudeCode,
		ProviderID: providerID,
		Name:       "Anthropic",
		KeyStatus:  protocol.AiKeyStatusOAuth,
		Status:     protocol.AiUsageStatusOK,
		Plan:       plan,
		Windows:    windows,
		Balance:    bal,
		FetchedAt:  now,
	}}, nil
}

func (c *ClaudeCode) readCredentials() (credentialsFile, bool, error) {
	dir := c.configDir()
	if dir == "" {
		return credentialsFile{}, false, nil
	}
	b, err := os.ReadFile(filepath.Join(dir, ".credentials.json"))
	if errors.Is(err, os.ErrNotExist) {
		return credentialsFile{}, false, nil
	}
	if err != nil {
		return credentialsFile{}, false, err
	}
	var cred credentialsFile
	if err := json.Unmarshal(b, &cred, json.RejectUnknownMembers(false)); err != nil {
		return credentialsFile{}, false, err
	}
	return cred, true, nil
}
