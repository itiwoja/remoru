package pi

import (
	"context"
	"os"
	"testing"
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
