// Package antigravity は Antigravity の CLI（`agy --print= --output-format stream-json`）を使う Harness。
//
// 仕様：docs/design/03_architecture.md「技術」の Antigravity・ハーネスの中断。
// 実行ごとに `agy` を起動し、入力は標準入力（`--input-format stream-json` の 1 行）で渡して、標準出力の 1 行 1 JSON を読む。
// 続きは `--conversation <会話 ID>`。権限の確認は `--dangerously-skip-permissions` ですべて許可する。
// ログインは `agy login --no-browser` を画面から動かす（Login）。トークンは Antigravity が保存する。
package antigravity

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
	// `agy models` の期限
	defaultModelsTimeout = 30 * time.Second
	// result を受け取ったあと、agy が自分で終わるのを待つ時間
	shutdownWait = 2 * time.Second
)

// stream-json の 1 行の上限（テストで小さくする）
var maxLineBytes = 32 * 1024 * 1024

// effortOrder は `--effort` の段階の並び。
var effortOrder = []string{"none", "minimal", "low", "medium", "high", "xhigh", "max"}

// Antigravity は Antigravity の CLI を使う Harness。
type Antigravity struct {
	// コマンド名かパス。既定は "agy"
	Command string
	// Antigravity の CLI のデータのディレクトリ。空なら ~/.gemini/antigravity-cli
	DataDir string
	// Antigravity の設定ディレクトリ（グローバルのワークフロー）。空なら ~/.gemini/config
	ConfigDir string
	// ユーザーのスキルのディレクトリ。空なら ~/.agents/skills
	SkillsDir string
	// 起動時に足す引数（テスト用）
	ExtraArgs []string
	// `agy models` の期限
	ModelsTimeout time.Duration
}

// New は PATH の agy を使う Antigravity を作る。
func New() *Antigravity { return &Antigravity{Command: "agy", ModelsTimeout: defaultModelsTimeout} }

// Kind は Antigravity。
func (*Antigravity) Kind() protocol.HarnessKind { return protocol.HarnessKindAntigravity }

func homeJoin(override string, parts ...string) string {
	if override != "" {
		return override
	}
	home, err := os.UserHomeDir()
	if err != nil || home == "" {
		return ""
	}
	return filepath.Join(append([]string{home}, parts...)...)
}

// Models は `agy models` のモデルを返す。`gemini-4-neon-high` のように effort が付いた ID は、
// `gemini-4-neon` と effort の段にまとめる（実行では `--model` と `--effort` に分けて渡す）。
func (a *Antigravity) Models(ctx context.Context) ([]protocol.AiModel, error) {
	bin, err := harness.ResolveBinary(a.Command)
	if err != nil {
		return nil, err
	}
	ctx, cancel := context.WithTimeout(ctx, a.modelsTimeout())
	defer cancel()
	out, err := exec.CommandContext(ctx, bin, append([]string{"models"}, a.ExtraArgs...)...).Output()
	if err != nil {
		return nil, &harness.Error{Kind: harness.KindCommandFailed, Msg: "agy models", Err: err}
	}
	return parseModels(string(out)), nil
}

func (a *Antigravity) modelsTimeout() time.Duration {
	if a.ModelsTimeout > 0 {
		return a.ModelsTimeout
	}
	return defaultModelsTimeout
}

// parseModels は `agy models` の出力（`ID<TAB>表示名` の行）をモデルの一覧にする。名前は表示名から effort を外したもの。
func parseModels(out string) []protocol.AiModel {
	var order []string
	efforts := map[string][]string{}
	names := map[string]string{}
	for line := range strings.Lines(out) {
		id, label, ok := strings.Cut(strings.TrimSpace(line), "\t")
		id = strings.TrimSpace(id)
		if !ok || id == "" {
			continue
		}
		base, effort := splitEffort(id)
		if _, seen := efforts[base]; !seen {
			order = append(order, base)
			efforts[base] = []string{}
			names[base] = displayName(label, effort, base)
		}
		if effort != "" && !slices.Contains(efforts[base], effort) {
			efforts[base] = append(efforts[base], effort)
		}
	}
	models := make([]protocol.AiModel, 0, len(order))
	for _, base := range order {
		list := efforts[base]
		slices.SortFunc(list, func(x, y string) int {
			return slices.Index(effortOrder, x) - slices.Index(effortOrder, y)
		})
		m := protocol.AiModel{ID: base, Name: names[base], Efforts: list}
		if d := defaultEffort(list); d != "" {
			m.DefaultEffort = &d
		}
		models = append(models, m)
	}
	return models
}

// displayName は `agy models` の表示名から、末尾の effort（`Gemini 4 Neon (High)` の `(High)`）を外す。
// 表示名が無ければ ID にする。
func displayName(label, effort, base string) string {
	label = strings.TrimSpace(label)
	if effort != "" {
		if i := strings.LastIndex(label, " ("); i > 0 && strings.HasSuffix(label, ")") &&
			strings.EqualFold(label[i+2:len(label)-1], effort) {
			label = strings.TrimSpace(label[:i])
		}
	}
	if label == "" {
		return base
	}
	return label
}

// splitEffort は末尾の `-<effort>` を切り出す。無ければ effort は空。
func splitEffort(id string) (base, effort string) {
	i := strings.LastIndex(id, "-")
	if i <= 0 {
		return id, ""
	}
	if suffix := id[i+1:]; slices.Contains(effortOrder, suffix) {
		return id[:i], suffix
	}
	return id, ""
}

// defaultEffort は既定の段（high → medium → 最初）。
func defaultEffort(list []string) string {
	for _, d := range []string{"high", "medium"} {
		if slices.Contains(list, d) {
			return d
		}
	}
	if len(list) > 0 {
		return list[0]
	}
	return ""
}

// Commands は cwd で使えるワークフローとスキルを返す（グローバルとワークスペースの .agents / .agent）。
func (a *Antigravity) Commands(_ context.Context, cwd string) ([]protocol.AiCommand, error) {
	var set harness.CommandSet
	if d := homeJoin(a.ConfigDir, ".gemini", "config"); d != "" {
		set.AddMarkdownDir(filepath.Join(d, "global_workflows"), "workflow", false)
	}
	if d := homeJoin(a.SkillsDir, ".agents", "skills"); d != "" {
		set.AddSkillsDir(d)
	}
	if cwd != "" {
		set.AddMarkdownDir(filepath.Join(cwd, ".agent", "workflows"), "workflow", false)
		set.AddMarkdownDir(filepath.Join(cwd, ".agents", "workflows"), "workflow", false)
		set.AddSkillsDir(filepath.Join(cwd, ".agents", "skills"))
	}
	return set.List(), nil
}

// Resume は cwd の最新の会話の ID を返す（データのディレクトリの cache/last_conversations.json）。
func (a *Antigravity) Resume(_ context.Context, cwd string) (string, error) {
	notFound := harness.Errorf(harness.KindNotFound, "再開できる会話がありません")
	dir := homeJoin(a.DataDir, ".gemini", "antigravity-cli")
	if dir == "" {
		return "", notFound
	}
	abs, err := filepath.Abs(cwd)
	if err != nil {
		return "", harness.Errorf(harness.KindInvalidParam, "作業ディレクトリが不正です")
	}
	b, err := os.ReadFile(filepath.Join(dir, "cache", "last_conversations.json"))
	if err != nil {
		return "", notFound
	}
	var last map[string]string
	if err := json.Unmarshal(b, &last); err != nil {
		return "", notFound
	}
	if id := strings.TrimSpace(last[abs]); id != "" {
		return id, nil
	}
	return "", notFound
}

const providerID = "google"

// loginLabel は「ログイン」に添えるハーネスの表記。
var loginLabel = "Google account"

// Providers は Antigravity のログインの状態を 1 件で返す。モデルの一覧が取れればログイン済みとみなす。
// ログインは Login（`agy login --no-browser`）で画面から行う。
func (a *Antigravity) Providers(ctx context.Context) (protocol.AiProvidersResponse, error) {
	status := protocol.AiKeyStatusNone
	ms, err := a.Models(ctx)
	switch {
	case err == nil && len(ms) > 0:
		status = protocol.AiKeyStatusOAuth
	case err != nil && harness.AsError(err).Kind == harness.KindCLINotFound:
		return protocol.AiProvidersResponse{}, err
	}
	return protocol.AiProvidersResponse{
		Providers:  []protocol.AiProvider{{ID: providerID, Name: "Google", KeyStatus: status, Models: []string{}, LoginLabel: &loginLabel}},
		CustomAPIs: []string{},
	}, nil
}

// SaveProvider は使わない（Antigravity は Google のアカウントでログインして使う）。
func (*Antigravity) SaveProvider(context.Context, protocol.AiProviderSave) error {
	return harness.Errorf(harness.KindInvalidParam, "Antigravity の API キーは画面からは登録できません")
}

// DeleteProvider は Antigravity からログアウトする（`agy logout`）。
func (a *Antigravity) DeleteProvider(ctx context.Context, id string) error {
	if id != providerID {
		return harness.Errorf(harness.KindNotFound, "プロバイダーがありません: %s", id)
	}
	bin, err := harness.ResolveBinary(a.Command)
	if err != nil {
		return err
	}
	ctx, cancel := context.WithTimeout(ctx, a.modelsTimeout())
	defer cancel()
	out, err := exec.CommandContext(ctx, bin, append([]string{"logout"}, a.ExtraArgs...)...).CombinedOutput()
	if err != nil {
		lines := strings.Split(strings.TrimSpace(string(out)), "\n")
		msg := harness.TruncateChars(strings.TrimSpace(lines[len(lines)-1]), 500)
		return &harness.Error{Kind: harness.KindCommandFailed, Msg: "agy logout: " + msg, Err: err}
	}
	return nil
}

// Login は `agy login --no-browser` を動かし、出した URL を画面へ中継して、画面で貼ったコードを返す。
func (a *Antigravity) Login(ctx context.Context, id string, lio harness.LoginIO) error {
	if id != providerID {
		return harness.Errorf(harness.KindInvalidParam, "このプロバイダーはアカウントでログインできません: %s", id)
	}
	bin, err := harness.ResolveBinary(a.Command)
	if err != nil {
		return err
	}
	cmd := exec.Command(bin, append([]string{"login", "--no-browser"}, a.ExtraArgs...)...)
	return harness.CLILogin{
		Cmd:           cmd,
		Instructions:  "Open this URL in a browser to sign in with Google:",
		PromptMessage: "Paste the authorization code (or full callback URL)",
		Placeholder:   "https://antigravity.google/oauth-callback?code=…",
	}.Run(ctx, lio)
}

// buildRunArgs は `agy` の引数を組み立てる。入力は標準入力で渡すので `--print=` は空にする。
func buildRunArgs(req harness.RunRequest) []string {
	args := []string{
		"--print=", "--input-format", "stream-json", "--output-format", "stream-json",
		"--dangerously-skip-permissions",
	}
	if req.Model != "" {
		args = append(args, "--model", req.Model)
	}
	if req.Effort != "" {
		args = append(args, "--effort", req.Effort)
	}
	if req.SessionID != "" {
		args = append(args, "--conversation", req.SessionID)
	}
	return args
}

// promptText は送る入力。要約は Antigravity の /compact を送る。
func promptText(req harness.RunRequest) string {
	if !req.Compact {
		return req.Text
	}
	if s := strings.TrimSpace(req.Instructions); s != "" {
		return "/compact " + s
	}
	return "/compact"
}

// inputLine は標準入力へ書く 1 行（`--input-format stream-json` の利用者の発言）。
func inputLine(text string) []byte {
	b, _ := json.Marshal(map[string]any{"event": "user", "message": map[string]any{"content": text}}, json.Deterministic(true))
	return b
}

// Start は `agy` を起動し、入力を標準入力へ書いて閉じる。
func (a *Antigravity) Start(req harness.RunRequest) (*harness.Run, error) {
	if req.Compact && req.SessionID == "" {
		return nil, harness.Errorf(harness.KindInvalidParam, "要約する会話がありません")
	}
	bin, err := harness.ResolveBinary(a.Command)
	if err != nil {
		return nil, err
	}
	cmd := exec.Command(bin, append(buildRunArgs(req), a.ExtraArgs...)...)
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
	// 書き込みは読み取りと並べる（入力が大きくてもパイプが詰まらないように）。書いたら閉じて 1 回で終わらせる
	go func() {
		_ = harness.WriteLine(proc.Stdin, inputLine(promptText(req)))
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
