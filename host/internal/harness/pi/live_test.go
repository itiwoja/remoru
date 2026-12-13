package pi

import (
	"context"
	"os"
	"testing"
)

// 本物の pi で確かめる。REMORU_LIVE_PI=1 のときだけ動く（プロンプトは送らない）。
func TestLivePiModelsAndStatus(t *testing.T) {
	if os.Getenv("REMORU_LIVE_PI") != "1" {
		t.Skip("REMORU_LIVE_PI=1 のときだけ")
	}
	p := New()
	models, err := p.Models(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	st, err := p.SigninStatus(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	signed := 0
	for _, s := range st {
		if s.SignedIn {
			signed++
		}
	}
	t.Logf("models=%d providers=%d signedIn=%d", len(models), len(st), signed)
	if len(models) > 0 {
		t.Logf("first=%s efforts=%v", models[0].ID, models[0].Efforts)
	}
}
