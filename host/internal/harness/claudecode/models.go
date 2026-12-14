package claudecode

import (
	"bufio"
	"context"
	"encoding/json/v2"
	"errors"
	"io"
	"os"
	"os/exec"
	"slices"
	"strings"
	"time"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

// `initialize` の応答を待つ期限
const defaultModelsTimeout = 30 * time.Second

// initializeID は `initialize` の control_request の request_id。
const initializeID = "remoru-models"

// 既定の effort
const defaultEffort = "high"

// initModel は `initialize` の応答の models[] の 1 件。
type initModel struct {
	Value                 string   `json:"value"`
	DisplayName           string   `json:"displayName"`
	Overflow              bool     `json:"overflow"`
	SupportsEffort        bool     `json:"supportsEffort"`
	SupportedEffortLevels []string `json:"supportedEffortLevels"`
}

type controlResponse struct {
	Type     string `json:"type"`
	Response struct {
		Subtype   string `json:"subtype"`
		RequestID string `json:"request_id"`
		Error     string `json:"error"`
		Response  struct {
			Models []initModel `json:"models"`
		} `json:"response"`
	} `json:"response"`
}

// Models はログインしているアカウントで使えるモデルを返す。
// `claude -p` の stream-json に `initialize` の control_request を送り、応答の models[] を読む
// （Claude Code の /model の一覧と同じもの）。CLI が無ければ KindCLINotFound（メニューに出さない）。
func (c *ClaudeCode) Models(ctx context.Context) ([]protocol.AiModel, error) {
	bin, err := harness.ResolveBinary(c.Command)
	if err != nil {
		return nil, err
	}
	ctx, cancel := context.WithTimeout(ctx, c.modelsTimeout())
	defer cancel()
	args := append([]string{"-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"}, c.ExtraArgs...)
	cmd := exec.CommandContext(ctx, bin, args...)
	// プロジェクトの設定を読ませない
	cmd.Dir = os.TempDir()
	cmd.Stdin = strings.NewReader(`{"type":"control_request","request_id":"` + initializeID + `","request":{"subtype":"initialize"}}` + "\n")
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		return nil, &harness.Error{Kind: harness.KindCommandFailed, Msg: "claude -p", Err: err}
	}
	if err := cmd.Start(); err != nil {
		return nil, &harness.Error{Kind: harness.KindCommandFailed, Msg: "claude -p", Err: err}
	}
	defer func() {
		cancel()
		_ = cmd.Wait()
	}()
	list, err := readInitModels(stdout)
	if err != nil {
		if ctx.Err() != nil {
			return nil, &harness.Error{Kind: harness.KindCommandFailed, Msg: "claude のモデル一覧が時間内に返りません", Err: ctx.Err()}
		}
		return nil, err
	}
	return toModels(list), nil
}

// readInitModels は stream-json の行から `initialize` の応答を探して models[] を返す。
func readInitModels(r io.Reader) ([]initModel, error) {
	sc := bufio.NewScanner(r)
	sc.Buffer(make([]byte, 0, 64*1024), maxLineBytes)
	for sc.Scan() {
		line := sc.Bytes()
		if !strings.Contains(string(line), initializeID) {
			continue
		}
		var res controlResponse
		if err := json.Unmarshal(line, &res, json.RejectUnknownMembers(false)); err != nil {
			continue
		}
		if res.Type != "control_response" || res.Response.RequestID != initializeID {
			continue
		}
		if res.Response.Subtype != "success" {
			return nil, &harness.Error{Kind: harness.KindCommandFailed, Msg: "claude の initialize: " + harness.TruncateChars(res.Response.Error, 500)}
		}
		return res.Response.Response.Models, nil
	}
	if err := sc.Err(); err != nil {
		return nil, &harness.Error{Kind: harness.KindProtocol, Msg: "claude の stream-json を読めません", Err: err}
	}
	return nil, &harness.Error{Kind: harness.KindProtocol, Msg: "claude の initialize の応答がありません", Err: errors.New("EOF")}
}

// toModels はメニューに出すモデルにする。`default`（ほかのモデルの別名）と、
// /model で「その他」に回る古いモデル（overflow）は出さない。名前は正式なモデル名（Claude Opus 5.5）にする。
func toModels(list []initModel) []protocol.AiModel {
	out := make([]protocol.AiModel, 0, len(list))
	for _, m := range list {
		if m.Value == "" || m.Value == "default" || m.Overflow {
			continue
		}
		name := strings.TrimSpace(m.DisplayName)
		if name == "" {
			name = m.Value
		} else if !strings.HasPrefix(name, "Claude") {
			name = "Claude " + name
		}
		am := protocol.AiModel{ID: m.Value, Name: name, Efforts: []string{}}
		if m.SupportsEffort && len(m.SupportedEffortLevels) > 0 {
			am.Efforts = slices.Clone(m.SupportedEffortLevels)
			d := am.Efforts[len(am.Efforts)/2]
			if slices.Contains(am.Efforts, defaultEffort) {
				d = defaultEffort
			}
			am.DefaultEffort = &d
		}
		out = append(out, am)
	}
	return out
}

func (c *ClaudeCode) modelsTimeout() time.Duration {
	if c.ModelsTimeout > 0 {
		return c.ModelsTimeout
	}
	return defaultModelsTimeout
}
