package pi

import (
	"context"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

// loginPi は偽の SDK（testdata/fakepi）を使う Pi を作る。node が無ければ飛ばす。
func loginPi(t *testing.T) (*Pi, string) {
	t.Helper()
	if _, err := exec.LookPath("node"); err != nil {
		t.Skip("node がありません")
	}
	p, dir := providersPi(t)
	pkg, err := filepath.Abs(filepath.Join("testdata", "fakepi"))
	if err != nil {
		t.Fatal(err)
	}
	p.PackageDir = pkg
	return p, dir
}

// stepLog はログインの進み具合を記録する。
type stepLog struct {
	mu    sync.Mutex
	steps []protocol.AiLoginStep
	added chan struct{}
}

func newStepLog() *stepLog { return &stepLog{added: make(chan struct{}, 64)} }

func (l *stepLog) add(s protocol.AiLoginStep) {
	l.mu.Lock()
	l.steps = append(l.steps, s)
	l.mu.Unlock()
	l.added <- struct{}{}
}

// waitPrompt は n 個目の入力の求めを待つ。
func (l *stepLog) waitPrompt(t *testing.T, n int) protocol.AiLoginStep {
	t.Helper()
	deadline := time.After(10 * time.Second)
	for {
		l.mu.Lock()
		count := 0
		for _, s := range l.steps {
			if s.Kind == protocol.AiLoginStepPrompt {
				count++
				if count == n {
					l.mu.Unlock()
					return s
				}
			}
		}
		l.mu.Unlock()
		select {
		case <-l.added:
		case <-deadline:
			t.Fatalf("入力の求めが来ません: %+v", l.steps)
		}
	}
}

func (l *stepLog) kinds() []protocol.AiLoginStepKind {
	l.mu.Lock()
	defer l.mu.Unlock()
	var out []protocol.AiLoginStepKind
	for _, s := range l.steps {
		out = append(out, s.Kind)
	}
	return out
}

func TestProvidersLoginLabel(t *testing.T) {
	p, _ := loginPi(t)
	res, err := p.Providers(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	codex := findProvider(res.Providers, "openai-codex")
	if codex == nil || codex.LoginLabel == nil || *codex.LoginLabel != "OpenAI (ChatGPT Plus/Pro)" || codex.Name != "OpenAI Codex" || codex.KeyStatus != protocol.AiKeyStatusNone || codex.APIKey {
		t.Fatalf("%+v", codex)
	}
	if gh := findProvider(res.Providers, "github-copilot"); gh == nil || gh.LoginLabel == nil || *gh.LoginLabel != "Sign in with GitHub" {
		t.Fatalf("%+v", gh)
	}
	// Anthropic のアカウントのログインは出さない（API キーの組み込みとしては出す）
	if a := findProvider(res.Providers, "anthropic"); a == nil || a.LoginLabel != nil {
		t.Fatalf("%+v", a)
	}
	if o := findProvider(res.Providers, "openai"); o == nil || o.LoginLabel != nil || !o.APIKey {
		t.Fatalf("%+v", o)
	}
}

func TestLoginDeviceCode(t *testing.T) {
	p, dir := loginPi(t)
	log := newStepLog()
	answers := make(chan protocol.AiLoginAnswer, 2)
	errc := make(chan error, 1)
	go func() {
		errc <- p.Login(context.Background(), "openai-codex", harness.LoginIO{Step: log.add, Answers: answers})
	}()
	sel := log.waitPrompt(t, 1)
	if sel.Input != protocol.AiLoginInputSelect || len(sel.Options) != 2 || sel.Options[1].ID != "device" {
		t.Fatalf("%+v", sel)
	}
	answers <- protocol.AiLoginAnswer{PromptID: sel.PromptID, Value: "device"}
	code := log.waitPrompt(t, 2)
	// manual_code は text として出す
	if code.Input != protocol.AiLoginInputText || code.Message != "Paste the code" {
		t.Fatalf("%+v", code)
	}
	answers <- protocol.AiLoginAnswer{PromptID: code.PromptID, Value: "ok"}
	if err := <-errc; err != nil {
		t.Fatal(err)
	}
	log.mu.Lock()
	var device *protocol.AiLoginStep
	for i := range log.steps {
		if log.steps[i].Kind == protocol.AiLoginStepDeviceCode {
			device = &log.steps[i]
		}
	}
	log.mu.Unlock()
	if device == nil || device.Code != "WXYZ" || device.URL != "https://example.com/device" {
		t.Fatalf("%+v", log.kinds())
	}
	if got := readJSON(t, filepath.Join(dir, "auth.json")); got["openai-codex"] == nil {
		t.Fatal(got)
	}
}

func TestLoginDropsNonWebURL(t *testing.T) {
	p, _ := loginPi(t)
	log := newStepLog()
	answers := make(chan protocol.AiLoginAnswer, 2)
	errc := make(chan error, 1)
	go func() {
		errc <- p.Login(context.Background(), "openai-codex", harness.LoginIO{Step: log.add, Answers: answers})
	}()
	sel := log.waitPrompt(t, 1)
	answers <- protocol.AiLoginAnswer{PromptID: sel.PromptID, Value: "browser"}
	code := log.waitPrompt(t, 2)
	log.mu.Lock()
	var urls []string
	for _, s := range log.steps {
		if s.Kind == protocol.AiLoginStepURL {
			urls = append(urls, s.URL)
		}
	}
	log.mu.Unlock()
	if len(urls) != 1 || urls[0] != "https://example.com/authorize" {
		t.Fatal(urls)
	}
	// 失敗の理由は 1 行目だけ
	answers <- protocol.AiLoginAnswer{PromptID: code.PromptID, Value: "bad"}
	err := <-errc
	var he *harness.Error
	if !errors.As(err, &he) || he.Kind != harness.KindCommandFailed || he.Msg != "invalid code" {
		t.Fatal(err)
	}
}

func TestLoginCancel(t *testing.T) {
	p, _ := loginPi(t)
	log := newStepLog()
	ctx, cancel := context.WithCancel(context.Background())
	errc := make(chan error, 1)
	go func() {
		errc <- p.Login(ctx, "openai-codex", harness.LoginIO{Step: log.add, Answers: make(chan protocol.AiLoginAnswer)})
	}()
	log.waitPrompt(t, 1)
	cancel()
	select {
	case err := <-errc:
		if !errors.Is(err, context.Canceled) {
			t.Fatal(err)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("取り消しても終わりません")
	}
}

func TestLoginRejectsHiddenAndUnknown(t *testing.T) {
	p, _ := loginPi(t)
	for _, id := range []string{"anthropic", "openai", "nope"} {
		err := p.Login(context.Background(), id, harness.LoginIO{Step: func(protocol.AiLoginStep) {}, Answers: nil})
		var he *harness.Error
		if !errors.As(err, &he) || he.Kind != harness.KindInvalidParam || !strings.Contains(he.Error(), id) {
			t.Fatal(id, err)
		}
	}
}

func TestPackageDirFromBinary(t *testing.T) {
	// pi の実体（パッケージの中の cli.js へのリンク）から上へたどってパッケージを見つける
	root := t.TempDir()
	pkg := filepath.Join(root, "lib", "node_modules", "@earendil-works", "pi-coding-agent")
	if err := os.MkdirAll(filepath.Join(pkg, "dist", "bundle"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(pkg, "package.json"), []byte(`{"name":"@earendil-works/pi-coding-agent"}`), 0o644); err != nil {
		t.Fatal(err)
	}
	cli := filepath.Join(pkg, "dist", "bundle", "cli.js")
	if err := os.WriteFile(cli, []byte("#!/usr/bin/env node\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	bin := filepath.Join(root, "bin")
	if err := os.Mkdir(bin, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(cli, filepath.Join(bin, "pi")); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", bin)
	got, err := (&Pi{Command: "pi"}).packageDir()
	if err != nil || got != pkg {
		t.Fatal(got, err)
	}
	// 見つからなければ設定のエラー
	if err := os.WriteFile(filepath.Join(pkg, "package.json"), []byte(`{"name":"other"}`), 0o644); err != nil {
		t.Fatal(err)
	}
	var he *harness.Error
	if _, err := (&Pi{Command: "pi"}).packageDir(); !errors.As(err, &he) || he.Kind != harness.KindConfig {
		t.Fatal(err)
	}
}
