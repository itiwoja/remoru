package protocol

import (
	"encoding/json/v2"
	"fmt"
)

// アカウントでのログインの進み具合（`ai.login.step` の `step`）。仕様は docs/design/05_api.md の `ai.login.*`。
//
// JSON では `kind` で形が変わる判別共用体なので、TS の定義は tygo.yaml の frontmatter に手で書く。

// AiLoginStepKind はログインの進み具合の種類。
type AiLoginStepKind string

const (
	// 開くページ
	AiLoginStepURL AiLoginStepKind = "url"
	// デバイスコードと入れるページ
	AiLoginStepDeviceCode AiLoginStepKind = "device_code"
	// 入力の求め
	AiLoginStepPrompt AiLoginStepKind = "prompt"
	// ほかの方法で済んで入力が要らなくなった
	AiLoginStepPromptClosed AiLoginStepKind = "prompt_closed"
	// 案内
	AiLoginStepInfo AiLoginStepKind = "info"
	// 進み具合の文
	AiLoginStepProgress AiLoginStepKind = "progress"
	// 終わり（最後に 1 回）
	AiLoginStepDone AiLoginStepKind = "done"
)

// AiLoginInput は入力の求めの種類。
type AiLoginInput string

const (
	AiLoginInputText   AiLoginInput = "text"
	AiLoginInputSecret AiLoginInput = "secret"
	AiLoginInputSelect AiLoginInput = "select"
)

// AiLoginStatus はログインの終わり方。
type AiLoginStatus string

const (
	AiLoginCompleted AiLoginStatus = "completed"
	AiLoginCancelled AiLoginStatus = "cancelled"
	AiLoginFailed    AiLoginStatus = "failed"
)

// AiLoginStep はログインの進み具合 1 つ。Kind に合うフィールドだけを使う。
type AiLoginStep struct {
	Kind AiLoginStepKind
	// url・device_code
	URL string
	// url
	Instructions string
	// device_code
	Code string
	// prompt・prompt_closed
	PromptID string
	// prompt
	Input       AiLoginInput
	Placeholder string
	Options     []AiLoginOption
	// prompt・info・progress
	Message string
	// info
	Links []AiLoginLink
	// done
	Status AiLoginStatus
	Error  string
}

type loginURLStep struct {
	Kind         AiLoginStepKind `json:"kind"`
	URL          string          `json:"url"`
	Instructions string          `json:"instructions"`
}

type loginDeviceStep struct {
	Kind AiLoginStepKind `json:"kind"`
	URL  string          `json:"url"`
	Code string          `json:"code"`
}

type loginPromptStep struct {
	Kind        AiLoginStepKind `json:"kind"`
	PromptID    string          `json:"promptId"`
	Input       AiLoginInput    `json:"input"`
	Message     string          `json:"message"`
	Placeholder string          `json:"placeholder"`
	Options     []AiLoginOption `json:"options"`
}

type loginPromptClosedStep struct {
	Kind     AiLoginStepKind `json:"kind"`
	PromptID string          `json:"promptId"`
}

type loginInfoStep struct {
	Kind    AiLoginStepKind `json:"kind"`
	Message string          `json:"message"`
	Links   []AiLoginLink   `json:"links"`
}

type loginProgressStep struct {
	Kind    AiLoginStepKind `json:"kind"`
	Message string          `json:"message"`
}

type loginDoneStep struct {
	Kind   AiLoginStepKind `json:"kind"`
	Status AiLoginStatus   `json:"status"`
	Error  *string         `json:"error"`
}

// MarshalJSON は Kind に合うフィールドだけを書く。
func (s AiLoginStep) MarshalJSON() ([]byte, error) {
	switch s.Kind {
	case AiLoginStepURL:
		return json.Marshal(loginURLStep{s.Kind, s.URL, s.Instructions})
	case AiLoginStepDeviceCode:
		return json.Marshal(loginDeviceStep{s.Kind, s.URL, s.Code})
	case AiLoginStepPrompt:
		opts := s.Options
		if opts == nil {
			opts = []AiLoginOption{}
		}
		return json.Marshal(loginPromptStep{s.Kind, s.PromptID, s.Input, s.Message, s.Placeholder, opts})
	case AiLoginStepPromptClosed:
		return json.Marshal(loginPromptClosedStep{s.Kind, s.PromptID})
	case AiLoginStepInfo:
		links := s.Links
		if links == nil {
			links = []AiLoginLink{}
		}
		return json.Marshal(loginInfoStep{s.Kind, s.Message, links})
	case AiLoginStepProgress:
		return json.Marshal(loginProgressStep{s.Kind, s.Message})
	case AiLoginStepDone:
		var e *string
		if s.Error != "" {
			e = &s.Error
		}
		return json.Marshal(loginDoneStep{s.Kind, s.Status, e})
	}
	return nil, fmt.Errorf("protocol: unknown login step kind %q", s.Kind)
}
