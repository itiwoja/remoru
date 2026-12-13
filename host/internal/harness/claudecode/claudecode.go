// Package claudecode は Claude Code の CLI（`claude -p --output-format stream-json`）を使う Harness。
//
// 仕様：docs/design/03_architecture.md「技術」の Claude Code・ハーネスの中断。
// 実行ごとに `claude -p` を起動し、標準入力でユーザーの入力を渡して、標準出力の 1 行 1 JSON を読む。
// 続きは `--resume <会話 ID>`。権限の確認は `bypassPermissions` ですべて許可する。
// ログインは `claude auth login` を画面から動かす（Login）。トークンは Claude Code が保存する。
package claudecode

import (
	"context"
	"encoding/json/v2"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

const (
	// `claude auth status` の期限
	defaultStatusTimeout = 15 * time.Second
	// result を受け取ったあと、Claude Code が自分で終わるのを待つ時間
	shutdownWait = 2 * time.Second
)

// stream-json の 1 行の上限（テストで小さくする）
var maxLineBytes = 32 * 1024 * 1024

// efforts は `--effort` の段階（Claude Code の並び）。
var efforts = []string{"low", "medium", "high", "xhigh", "max"}

// models はメニューに出すモデル。Claude Code は一覧を返す口を持たないので、最新のモデルを指す別名を並べる。
var models = []struct {
	id     string
	effort bool
}{
	{"fable", true},
	{"opus", true},
	{"sonnet", true},
	{"haiku", false},
}

// 既定の effort
const defaultEffort = "high"

// ClaudeCode は Claude Code の CLI を使う Harness。
type ClaudeCode struct {
	// コマンド名かパス。既定は "claude"
	Command string
	// Claude Code の設定ディレクトリ。空なら $CLAUDE_CONFIG_DIR、無ければ ~/.claude
	ConfigDir string
	// 起動時に足す引数（テスト用）
	ExtraArgs []string
	// `claude auth status` の期限
	StatusTimeout time.Duration
}

// New は PATH の claude を使う ClaudeCode を作る。
func New() *ClaudeCode { return &ClaudeCode{Command: "claude", StatusTimeout: defaultStatusTimeout} }

// Kind は Claude Code。
func (*ClaudeCode) Kind() protocol.HarnessKind { return protocol.HarnessKindClaudeCode }

// Models は Claude Code の別名のモデルを返す。CLI が無ければ KindCLINotFound（メニューに出さない）。
func (c *ClaudeCode) Models(context.Context) ([]protocol.AiModel, error) {
	if _, err := harness.ResolveBinary(c.Command); err != nil {
		return nil, err
	}
	out := make([]protocol.AiModel, 0, len(models))
	for _, m := range models {
		am := protocol.AiModel{ID: m.id, Efforts: []string{}}
		if m.effort {
			am.Efforts = slices.Clone(efforts)
			d := defaultEffort
			am.DefaultEffort = &d
		}
		out = append(out, am)
	}
	return out, nil
}

// configDir は Claude Code の設定ディレクトリ。ホームが取れなければ空。
func (c *ClaudeCode) configDir() string {
	if c.ConfigDir != "" {
		return c.ConfigDir
	}
	if d := os.Getenv("CLAUDE_CONFIG_DIR"); d != "" {
		return d
	}
	home, err := os.UserHomeDir()
	if err != nil || home == "" {
		return ""
	}
	return filepath.Join(home, ".claude")
}

// Commands は cwd で使えるカスタムコマンドとスキルを返す（ユーザーの設定とプロジェクトの .claude）。
func (c *ClaudeCode) Commands(_ context.Context, cwd string) ([]protocol.AiCommand, error) {
	var roots []string
	if d := c.configDir(); d != "" {
		roots = append(roots, d)
	}
	if cwd != "" {
		roots = append(roots, filepath.Join(cwd, ".claude"))
	}
	return listCommands(roots), nil
}

// Resume は cwd の最新の会話の ID を返す（~/.claude/projects/<cwd を詰めた名前>/ の一番新しい .jsonl）。
func (c *ClaudeCode) Resume(_ context.Context, cwd string) (string, error) {
	dir := c.configDir()
	if dir == "" {
		return "", harness.Errorf(harness.KindNotFound, "再開できる会話がありません")
	}
	abs, err := filepath.Abs(cwd)
	if err != nil {
		return "", harness.Errorf(harness.KindInvalidParam, "作業ディレクトリが不正です")
	}
	entries, err := os.ReadDir(filepath.Join(dir, "projects", projectDirName(abs)))
	if err != nil {
		return "", harness.Errorf(harness.KindNotFound, "再開できる会話がありません")
	}
	var best string
	var bestTime time.Time
	for _, e := range entries {
		name, ok := strings.CutSuffix(e.Name(), ".jsonl")
		if !ok || e.IsDir() || name == "" {
			continue
		}
		info, err := e.Info()
		if err != nil || info.Size() == 0 {
			continue
		}
		if best == "" || info.ModTime().After(bestTime) {
			best, bestTime = name, info.ModTime()
		}
	}
	if best == "" {
		return "", harness.Errorf(harness.KindNotFound, "再開できる会話がありません")
	}
	return best, nil
}

// projectDirName は Claude Code が会話を置くディレクトリ名（英数字以外を - にする）。
func projectDirName(abs string) string {
	b := []byte(abs)
	for i, ch := range b {
		if !(ch >= 'a' && ch <= 'z' || ch >= 'A' && ch <= 'Z' || ch >= '0' && ch <= '9') {
			b[i] = '-'
		}
	}
	return string(b)
}

const providerID = "anthropic"

// loginLabel は「ログイン」に添えるハーネスの表記。
var loginLabel = "Claude account"

// Providers は Claude Code のログインの状態を 1 件で返す（`claude auth status`）。
// ログインは Login（`claude auth login`）で画面から行う。API キーは画面からは登録しない。
func (c *ClaudeCode) Providers(ctx context.Context) (protocol.AiProvidersResponse, error) {
	status := protocol.AiKeyStatusNone
	if os.Getenv("ANTHROPIC_API_KEY") != "" {
		status = protocol.AiKeyStatusEnv
	} else if st, err := c.authStatus(ctx); err != nil {
		return protocol.AiProvidersResponse{}, err
	} else if st.LoggedIn {
		status = protocol.AiKeyStatusOAuth
		if strings.Contains(strings.ToLower(st.AuthMethod), "key") {
			status = protocol.AiKeyStatusAPIKey
		}
	}
	return protocol.AiProvidersResponse{
		Providers: []protocol.AiProvider{{
			ID: providerID, Name: "Anthropic", KeyStatus: status, Models: []string{}, LoginLabel: &loginLabel,
		}},
		CustomAPIs: []string{},
	}, nil
}

type authStatus struct {
	LoggedIn   bool   `json:"loggedIn"`
	AuthMethod string `json:"authMethod"`
}

func (c *ClaudeCode) authStatus(ctx context.Context) (authStatus, error) {
	bin, err := harness.ResolveBinary(c.Command)
	if err != nil {
		return authStatus{}, err
	}
	ctx, cancel := context.WithTimeout(ctx, c.statusTimeout())
	defer cancel()
	out, err := exec.CommandContext(ctx, bin, append([]string{"auth", "status"}, c.ExtraArgs...)...).Output()
	var st authStatus
	// ログインしていないと 0 以外で終わることがあるので、読めた JSON を正にする
	if jerr := json.Unmarshal(out, &st, json.RejectUnknownMembers(false)); jerr != nil {
		if err != nil {
			return authStatus{}, &harness.Error{Kind: harness.KindCommandFailed, Msg: "claude auth status", Err: err}
		}
		return authStatus{}, &harness.Error{Kind: harness.KindProtocol, Msg: "claude auth status の出力を読めません", Err: jerr}
	}
	return st, nil
}

// SaveProvider は使わない（API キーは Claude Code の設定か環境変数で渡す）。
func (*ClaudeCode) SaveProvider(context.Context, protocol.AiProviderSave) error {
	return harness.Errorf(harness.KindInvalidParam, "Claude Code の API キーは画面からは登録できません")
}

// DeleteProvider は Claude Code からログアウトする（`claude auth logout`）。
func (c *ClaudeCode) DeleteProvider(ctx context.Context, id string) error {
	if id != providerID {
		return harness.Errorf(harness.KindNotFound, "プロバイダーがありません: %s", id)
	}
	bin, err := harness.ResolveBinary(c.Command)
	if err != nil {
		return err
	}
	ctx, cancel := context.WithTimeout(ctx, c.statusTimeout())
	defer cancel()
	out, err := exec.CommandContext(ctx, bin, append([]string{"auth", "logout"}, c.ExtraArgs...)...).CombinedOutput()
	if err != nil {
		return &harness.Error{Kind: harness.KindCommandFailed, Msg: "claude auth logout: " + lastLine(string(out)), Err: err}
	}
	return nil
}

// ログインの方法（`claude auth login` の --claudeai / --console）
const (
	methodClaudeAI = "claudeai"
	methodConsole  = "console"
	methodPromptID = "method"
)

// Login は `claude auth login` を動かし、出した URL を画面へ中継して、画面で貼ったコードを返す。
// 先に、サブスクリプションと Anthropic Console のどちらでログインするかを選んでもらう。
func (c *ClaudeCode) Login(ctx context.Context, id string, lio harness.LoginIO) error {
	if id != providerID {
		return harness.Errorf(harness.KindInvalidParam, "このプロバイダーはアカウントでログインできません: %s", id)
	}
	bin, err := harness.ResolveBinary(c.Command)
	if err != nil {
		return err
	}
	lio.Step(protocol.AiLoginStep{
		Kind: protocol.AiLoginStepPrompt, PromptID: methodPromptID, Input: protocol.AiLoginInputSelect,
		Message: "Select login method",
		Options: []protocol.AiLoginOption{
			{ID: methodClaudeAI, Label: "Claude account with subscription", Description: "Pro, Max, Team, or Enterprise"},
			{ID: methodConsole, Label: "Anthropic Console account", Description: "API usage billing"},
		},
	})
	var method string
	for method == "" {
		select {
		case <-ctx.Done():
			return ctx.Err()
		case a := <-lio.Answers:
			if a.PromptID == methodPromptID && (a.Value == methodClaudeAI || a.Value == methodConsole) {
				method = a.Value
			}
		}
	}
	cmd := exec.Command(bin, append([]string{"auth", "login", "--" + method}, c.ExtraArgs...)...)
	cmd.Env = loginEnv(os.Environ())
	return harness.CLILogin{
		Cmd:           cmd,
		Instructions:  "Open this page, sign in, and copy the code shown.",
		PromptMessage: "Paste code here",
		Placeholder:   "code#state",
		PromptEchoes:  []string{"Paste code here if prompted >"},
	}.Run(ctx, lio)
}

// loginEnv はホストの画面でブラウザを開かせない環境（ログインのページは画面の端末で開く）。
func loginEnv(env []string) []string {
	out := make([]string, 0, len(env)+1)
	for _, kv := range env {
		k, _, _ := strings.Cut(kv, "=")
		switch k {
		case "BROWSER", "DISPLAY", "WAYLAND_DISPLAY":
			continue
		}
		out = append(out, kv)
	}
	return append(out, "BROWSER=false")
}

func (c *ClaudeCode) statusTimeout() time.Duration {
	if c.StatusTimeout > 0 {
		return c.StatusTimeout
	}
	return defaultStatusTimeout
}

// lastLine は CLI の出力の最後の空でない行。
func lastLine(s string) string {
	lines := strings.Split(strings.TrimSpace(s), "\n")
	return harness.TruncateChars(strings.TrimSpace(lines[len(lines)-1]), 500)
}

// buildRunArgs は `claude -p` の引数を組み立てる。
func buildRunArgs(req harness.RunRequest) []string {
	args := []string{
		"-p", "--output-format", "stream-json", "--verbose", "--include-partial-messages",
		"--permission-mode", "bypassPermissions",
	}
	if req.Model != "" {
		args = append(args, "--model", req.Model)
	}
	if req.Effort != "" {
		args = append(args, "--effort", req.Effort)
	}
	if req.SessionID != "" {
		args = append(args, "--resume", req.SessionID)
	}
	return args
}

// promptText は標準入力へ渡す入力。要約は Claude Code の /compact を送る。
func promptText(req harness.RunRequest) string {
	if !req.Compact {
		return req.Text
	}
	if s := strings.TrimSpace(req.Instructions); s != "" {
		return "/compact " + s
	}
	return "/compact"
}

// Start は `claude -p` を起動し、入力を標準入力へ書いて閉じる。
func (c *ClaudeCode) Start(req harness.RunRequest) (*harness.Run, error) {
	if req.Compact && req.SessionID == "" {
		return nil, harness.Errorf(harness.KindInvalidParam, "要約する会話がありません")
	}
	bin, err := harness.ResolveBinary(c.Command)
	if err != nil {
		return nil, err
	}
	cmd := exec.Command(bin, append(buildRunArgs(req), c.ExtraArgs...)...)
	cmd.Dir = req.Cwd
	proc, err := harness.Start(cmd, harness.Pipes{Stdin: true, Stdout: true, Stderr: true})
	if err != nil {
		return nil, err
	}
	run, w := harness.NewRun()
	go drive(proc, req, maxLineBytes, w)
	return run, nil
}

// drive は 1 回の実行を動かす。どう終わっても最後に Finish を 1 回だけ呼ぶ。
func drive(proc *harness.Proc, req harness.RunRequest, lineLimit int, w *harness.RunWriter) {
	defer proc.Close()
	p := newParser(req.Cwd, req.Compact)
	tail, tailDone := harness.DrainStderr(proc.Stderr)
	stop := func(d harness.Done) {
		proc.Terminate(harness.AbortGrace)
		w.Finish(d)
	}
	select {
	case <-w.Aborted():
		stop(harness.Aborted(nil))
		return
	default:
	}
	// 書き込みは読み取りと並べる（入力が大きくてもパイプが詰まらないように）
	go func() {
		_, _ = io.WriteString(proc.Stdin, promptText(req))
		proc.Stdin.Close()
	}()
	quit := make(chan struct{})
	defer close(quit)
	lines := harness.ReadLines(proc.Stdout, lineLimit, "stream-json", quit)
	for {
		var lr harness.LineResult
		select {
		case <-w.Aborted():
			stop(harness.Aborted(p.usage()))
			return
		case lr = <-lines:
		}
		if lr.Err == io.EOF {
			status := ""
			if proc.Shutdown(shutdownWait) {
				status = proc.StatusText()
			}
			select {
			case <-tailDone:
			case <-time.After(shutdownWait):
			}
			w.Finish(p.finishOnEOF(status, tail.String()))
			return
		}
		if lr.Err != nil {
			he := harness.AsError(lr.Err)
			stop(harness.Failed(he.Code(), he.Error(), p.usage()))
			return
		}
		res, err := p.feed(lr.Line)
		if err != nil {
			he := harness.AsError(err)
			stop(harness.Failed(he.Code(), he.Error(), p.usage()))
			return
		}
		for _, ev := range res.events {
			if !w.Send(ev) {
				stop(harness.Aborted(p.usage()))
				return
			}
		}
		if res.done != nil {
			proc.Shutdown(shutdownWait)
			w.Finish(*res.done)
			return
		}
	}
}
