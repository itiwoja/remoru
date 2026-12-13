package pi

import (
	"context"
	"errors"
	"os"
	"slices"
	"testing"
	"time"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

// 本物の pi で確かめる。REMORU_LIVE_PI=1 のときだけ動く（プロンプトは送らない）。
func TestLivePiModels(t *testing.T) {
	if os.Getenv("REMORU_LIVE_PI") != "1" {
		t.Skip("REMORU_LIVE_PI=1 のときだけ")
	}
	p := New()
	models, err := p.Models(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	t.Logf("models=%d", len(models))
	if len(models) > 0 {
		t.Logf("first=%s efforts=%v", models[0].ID, models[0].Efforts)
	}
}

// 本物の pi の SDK でログインを始め、方法の選択とデバイスコードまで進めてから取り消す（何も保存しない）。
func TestLivePiLoginCancel(t *testing.T) {
	if os.Getenv("REMORU_LIVE_PI") != "1" {
		t.Skip("REMORU_LIVE_PI=1 のときだけ")
	}
	p := New()
	res, err := p.Providers(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	codex := findProvider(res.Providers, "openai-codex")
	if codex == nil || codex.LoginLabel == nil {
		t.Fatalf("openai-codex にログインできません: %+v", codex)
	}
	log := newStepLog()
	answers := make(chan protocol.AiLoginAnswer, 1)
	ctx, cancel := context.WithCancel(context.Background())
	errc := make(chan error, 1)
	go func() { errc <- p.Login(ctx, "openai-codex", harness.LoginIO{Step: log.add, Answers: answers}) }()
	sel := log.waitPrompt(t, 1)
	t.Logf("select: %s %+v", sel.Message, sel.Options)
	answers <- protocol.AiLoginAnswer{PromptID: sel.PromptID, Value: "device_code"}
	deadline := time.After(20 * time.Second)
	for !slices.Contains(log.kinds(), protocol.AiLoginStepDeviceCode) {
		select {
		case <-log.added:
		case <-deadline:
			t.Fatalf("デバイスコードが来ません: %v", log.kinds())
		}
	}
	cancel()
	if err := <-errc; !errors.Is(err, context.Canceled) {
		t.Fatal(err)
	}
}
