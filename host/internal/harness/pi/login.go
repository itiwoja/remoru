package pi

import (
	"context"
	_ "embed"
	"encoding/json/v2"
	"errors"
	"io"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

// アカウントでのログイン（docs/design/01_requirements.md「AI のプロバイダー登録」・03「技術」の Pi）。
//
// Pi の CLI のログイン（`pi auth login`）は端末が前提で機械向けの口が無いため、
// 埋め込んだ login.mjs を node で動かし、Pi の SDK の ModelRuntime.login を呼ぶ。

//go:embed login.mjs
var loginScript string

// piPackageNames は Pi の npm パッケージの名前（新しい順）。
var piPackageNames = []string{"@earendil-works/pi-coding-agent", "@mariozechner/pi-coding-agent"}

// hiddenLogins は画面に出さないアカウントのログイン。
// Anthropic は他社のハーネスでのサブスクリプション（Claude Pro/Max）の利用を認めていない。
var hiddenLogins = map[string]bool{"anthropic": true}

// 補助スクリプトの 1 行の上限
const maxLoginLine = 64 * 1024

// loginProvider はアカウントでログインできるプロバイダー。
type loginProvider struct {
	ID    string `json:"id"`
	Name  string `json:"name"`
	Label string `json:"label"`
}

// loginCache はログインできるプロバイダーの一覧を覚えておく（取るたびに node を起動すると遅い）。
type loginCache struct {
	mu        sync.Mutex
	providers []loginProvider
	ok        bool
}

func (p *Pi) cache() *loginCache {
	p.cacheOnce.Do(func() { p.logins = &loginCache{} })
	return p.logins
}

// packageDir は Pi のパッケージのディレクトリ。pi の実体から上へたどり、package.json の名前で見つける。
func (p *Pi) packageDir() (string, error) {
	if p.PackageDir != "" {
		return p.PackageDir, nil
	}
	bin, err := harness.ResolveBinary(p.Command)
	if err != nil {
		return "", err
	}
	real, err := filepath.EvalSymlinks(bin)
	if err != nil {
		return "", &harness.Error{Kind: harness.KindConfig, Msg: "pi の実体が分かりません", Err: err}
	}
	for dir := filepath.Dir(real); ; dir = filepath.Dir(dir) {
		if b, err := os.ReadFile(filepath.Join(dir, "package.json")); err == nil {
			var pkg struct {
				Name string `json:"name"`
			}
			if json.Unmarshal(b, &pkg, json.RejectUnknownMembers(false)) == nil {
				for _, n := range piPackageNames {
					if pkg.Name == n {
						return dir, nil
					}
				}
			}
		}
		if parent := filepath.Dir(dir); parent == dir {
			break
		}
	}
	return "", harness.Errorf(harness.KindConfig, "Pi のパッケージが見つかりません")
}

// helperCommand は補助スクリプトを動かすコマンドを作る。
func (p *Pi) helperCommand(args ...string) (*exec.Cmd, error) {
	node := p.Node
	if node == "" {
		node = "node"
	}
	bin, err := harness.ResolveBinary(node)
	if err != nil {
		return nil, err
	}
	pkg, err := p.packageDir()
	if err != nil {
		return nil, err
	}
	dir := p.agentDir()
	if dir == "" {
		return nil, harness.Errorf(harness.KindConfig, "Pi の設定ディレクトリが分かりません")
	}
	cmd := exec.Command(bin, append([]string{"--input-type=module", "-e", loginScript, pkg, dir}, args...)...)
	cmd.Env = append(os.Environ(), "PI_CODING_AGENT_DIR="+dir)
	cmd.Dir = dir
	return cmd, nil
}

// loginProviders はアカウントでログインできるプロバイダーを返す（画面に出さないものを除く）。
func (p *Pi) loginProviders(ctx context.Context) ([]loginProvider, error) {
	c := p.cache()
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.ok {
		return c.providers, nil
	}
	cmd, err := p.helperCommand("list")
	if err != nil {
		return nil, err
	}
	proc, err := harness.Start(cmd, harness.Pipes{Stdout: true, Stderr: true})
	if err != nil {
		return nil, err
	}
	defer proc.Close()
	tail, tailDone := harness.DrainStderr(proc.Stderr)
	quit := make(chan struct{})
	defer close(quit)
	lines := readLines(proc.Stdout, maxLoginLine, quit)
	timer := time.NewTimer(p.rpcTimeout())
	defer timer.Stop()
	for {
		select {
		case <-ctx.Done():
			proc.Terminate(harness.AbortGrace)
			return nil, ctx.Err()
		case <-timer.C:
			proc.Terminate(harness.AbortGrace)
			return nil, harness.Errorf(harness.KindProtocol, "ログインできるプロバイダーの一覧がタイムアウトしました")
		case lr := <-lines:
			if lr.err != nil {
				proc.Shutdown(shutdownWait)
				<-tailDone
				return nil, &harness.Error{Kind: harness.KindProtocol, Msg: "ログインできるプロバイダーの一覧を取れません", Err: errors.New(strings.TrimSpace(tail.String()))}
			}
			var msg struct {
				T         string          `json:"t"`
				Providers []loginProvider `json:"providers"`
			}
			if json.Unmarshal([]byte(lr.line), &msg, json.RejectUnknownMembers(false)) != nil || msg.T != "providers" {
				continue
			}
			out := make([]loginProvider, 0, len(msg.Providers))
			for _, lp := range msg.Providers {
				if lp.ID == "" || hiddenLogins[lp.ID] || !providerIDPattern.MatchString(lp.ID) {
					continue
				}
				if lp.Name == "" {
					lp.Name = lp.ID
				}
				if lp.Label == "" {
					lp.Label = lp.Name
				}
				out = append(out, lp)
			}
			proc.Shutdown(shutdownWait)
			c.providers, c.ok = out, true
			return out, nil
		}
	}
}

// helperMsg は補助スクリプトの 1 行。
type helperMsg struct {
	T       string `json:"t"`
	Message string `json:"message"`
	Step    struct {
		Kind         string                   `json:"kind"`
		URL          string                   `json:"url"`
		Instructions string                   `json:"instructions"`
		Code         string                   `json:"code"`
		PromptID     string                   `json:"promptId"`
		Input        string                   `json:"input"`
		Message      string                   `json:"message"`
		Placeholder  string                   `json:"placeholder"`
		Options      []protocol.AiLoginOption `json:"options"`
		Links        []protocol.AiLoginLink   `json:"links"`
	} `json:"step"`
}

// webURL は http・https の URL だけを通す。
func webURL(s string) (string, bool) {
	u, err := url.Parse(s)
	if err != nil || (u.Scheme != "http" && u.Scheme != "https") || u.Host == "" {
		return "", false
	}
	return u.String(), true
}

// toStep は補助スクリプトの進み具合を画面へ送る形にする。送れないもの（http・https 以外の URL など）は false。
func (m helperMsg) toStep() (protocol.AiLoginStep, bool) {
	s := m.Step
	switch protocol.AiLoginStepKind(s.Kind) {
	case protocol.AiLoginStepURL:
		u, ok := webURL(s.URL)
		return protocol.AiLoginStep{Kind: protocol.AiLoginStepURL, URL: u, Instructions: s.Instructions}, ok
	case protocol.AiLoginStepDeviceCode:
		u, ok := webURL(s.URL)
		return protocol.AiLoginStep{Kind: protocol.AiLoginStepDeviceCode, URL: u, Code: s.Code}, ok && s.Code != ""
	case protocol.AiLoginStepPrompt:
		input := protocol.AiLoginInput(s.Input)
		switch input {
		case protocol.AiLoginInputText, protocol.AiLoginInputSecret, protocol.AiLoginInputSelect:
		default:
			input = protocol.AiLoginInputText
		}
		return protocol.AiLoginStep{
			Kind: protocol.AiLoginStepPrompt, PromptID: s.PromptID, Input: input,
			Message: s.Message, Placeholder: s.Placeholder, Options: s.Options,
		}, s.PromptID != ""
	case protocol.AiLoginStepPromptClosed:
		return protocol.AiLoginStep{Kind: protocol.AiLoginStepPromptClosed, PromptID: s.PromptID}, s.PromptID != ""
	case protocol.AiLoginStepInfo:
		links := make([]protocol.AiLoginLink, 0, len(s.Links))
		for _, l := range s.Links {
			if u, ok := webURL(l.URL); ok {
				links = append(links, protocol.AiLoginLink{URL: u, Label: l.Label})
			}
		}
		return protocol.AiLoginStep{Kind: protocol.AiLoginStepInfo, Message: s.Message, Links: links}, true
	case protocol.AiLoginStepProgress:
		return protocol.AiLoginStep{Kind: protocol.AiLoginStepProgress, Message: s.Message}, s.Message != ""
	}
	return protocol.AiLoginStep{}, false
}

// Login は補助スクリプトで providerID にアカウントでログインする。
func (p *Pi) Login(ctx context.Context, providerID string, lio harness.LoginIO) error {
	logins, err := p.loginProviders(ctx)
	if err != nil {
		return err
	}
	found := false
	for _, lp := range logins {
		if lp.ID == providerID {
			found = true
			break
		}
	}
	if !found {
		return harness.Errorf(harness.KindInvalidParam, "このプロバイダーはアカウントでログインできません: %s", providerID)
	}
	cmd, err := p.helperCommand("login", providerID)
	if err != nil {
		return err
	}
	proc, err := harness.Start(cmd, harness.Pipes{Stdin: true, Stdout: true, Stderr: true})
	if err != nil {
		return err
	}
	defer proc.Close()
	tail, tailDone := harness.DrainStderr(proc.Stderr)

	// 画面からの答えを標準入力へ書く。標準入力を閉じると補助スクリプトはログインを取り消す
	stopAnswers := make(chan struct{})
	answersDone := make(chan struct{})
	go func() {
		defer close(answersDone)
		for {
			select {
			case <-stopAnswers:
				return
			case a := <-lio.Answers:
				b, _ := json.Marshal(map[string]string{"promptId": a.PromptID, "value": a.Value})
				if harness.WriteLine(proc.Stdin, b) != nil {
					return
				}
			}
		}
	}()
	finish := func() {
		close(stopAnswers)
		<-answersDone
	}

	quit := make(chan struct{})
	defer close(quit)
	lines := readLines(proc.Stdout, maxLoginLine, quit)
	for {
		select {
		case <-ctx.Done():
			finish()
			proc.Stdin.Close()
			proc.Shutdown(shutdownWait)
			return ctx.Err()
		case lr := <-lines:
			if lr.err != nil {
				finish()
				proc.Shutdown(shutdownWait)
				<-tailDone
				if lr.err == io.EOF {
					lr.err = errors.New(strings.TrimSpace(tail.String()))
				}
				return &harness.Error{Kind: harness.KindProtocol, Msg: "ログインの補助スクリプトが途中で終わりました", Err: lr.err}
			}
			var msg helperMsg
			if json.Unmarshal([]byte(lr.line), &msg, json.RejectUnknownMembers(false)) != nil {
				continue
			}
			switch msg.T {
			case "step":
				if step, ok := msg.toStep(); ok {
					lio.Step(step)
				}
				continue
			case "done":
				finish()
				proc.Shutdown(shutdownWait)
				p.forgetLogins()
				return nil
			case "cancelled":
				finish()
				proc.Shutdown(shutdownWait)
				if ctx.Err() != nil {
					return ctx.Err()
				}
				return context.Canceled
			case "error":
				finish()
				proc.Shutdown(shutdownWait)
				return &harness.Error{Kind: harness.KindCommandFailed, Msg: firstLine(msg.Message)}
			}
		}
	}
}

// forgetLogins は一覧を取り直させる（ログインでプロバイダーが増えることがある）。
func (p *Pi) forgetLogins() {
	c := p.cache()
	c.mu.Lock()
	c.ok = false
	c.mu.Unlock()
}

func firstLine(s string) string {
	s = strings.TrimSpace(s)
	if i := strings.IndexByte(s, '\n'); i >= 0 {
		s = s[:i]
	}
	if r := []rune(s); len(r) > 500 {
		s = string(r[:500])
	}
	return s
}
