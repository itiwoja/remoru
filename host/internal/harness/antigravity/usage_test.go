package antigravity

import (
	"context"
	"os"
	"path/filepath"
	"testing"

	"github.com/itiwoja/remoru/internal/protocol"
)

func writeFakeAgy(t *testing.T, script string) string {
	t.Helper()
	p := filepath.Join(t.TempDir(), "agy")
	if err := os.WriteFile(p, []byte("#!/bin/sh\n"+script+"\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	return p
}

func TestUsageOK(t *testing.T) {
	bin := writeFakeAgy(t, `
if [ "$1" = "usage" ] && [ "$2" = "--json" ]; then
  cat <<'EOF'
{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.887,"reset_time":"2026-12-14T11:15:09Z"},{"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":1,"reset_time":""}]},{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0,"reset_time":"2026-12-20T13:58:07Z"}]}]}}}
EOF
  exit 0
fi
exit 1
`)
	a := &Antigravity{Command: bin}
	got, err := a.Usage(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 1 {
		t.Fatalf("expected 1 provider, got %d", len(got))
	}
	u := got[0]
	if u.Status != protocol.AiUsageStatusOK || u.ProviderID != "google" || u.KeyStatus != protocol.AiKeyStatusOAuth {
		t.Fatalf("unexpected provider: %+v", u)
	}
	if len(u.Windows) != 3 {
		t.Fatalf("expected 3 windows, got %d", len(u.Windows))
	}
	w0 := u.Windows[0]
	if w0.Group == nil || *w0.Group != "Gemini Models" || w0.RemainingPercent == nil || *w0.RemainingPercent != 88.7 || w0.UsedPercent == nil || *w0.UsedPercent != 11.3 {
		t.Fatalf("unexpected w0: %+v", w0)
	}
	if w0.ResetsAt == nil || *w0.ResetsAt != "2026-12-14T11:15:09Z" {
		t.Fatalf("unexpected reset: %+v", w0.ResetsAt)
	}
	w2 := u.Windows[2]
	if !w2.LimitReached || w2.RemainingPercent == nil || *w2.RemainingPercent != 0 {
		t.Fatalf("expected limit reached on w2: %+v", w2)
	}
}

func TestUsageNotLoggedIn(t *testing.T) {
	bin := writeFakeAgy(t, `echo "Error: not logged in. Please login first." >&2; exit 1`)
	a := &Antigravity{Command: bin}
	got, err := a.Usage(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 0 {
		t.Fatalf("expected empty when not logged in, got %+v", got)
	}
}

func TestUsageInvalidJSON(t *testing.T) {
	bin := writeFakeAgy(t, `echo "not json"`)
	a := &Antigravity{Command: bin}
	got, err := a.Usage(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 1 || got[0].Status != protocol.AiUsageStatusError || got[0].Error == nil {
		t.Fatalf("expected error status, got %+v", got)
	}
}
