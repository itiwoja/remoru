package antigravity

import (
	"context"
	"os"
	"path/filepath"
	"testing"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

// 本物の agy で確かめる。REMORU_LIVE_AGY=1 のときだけ動く（gemini-4-neon の low で 1 往復と要約をする）。
func TestLiveAntigravity(t *testing.T) {
	if os.Getenv("REMORU_LIVE_AGY") != "1" {
		t.Skip("REMORU_LIVE_AGY=1 のときだけ")
	}
	a := New()
	ctx := context.Background()
	models, err := a.Models(ctx)
	if err != nil || len(models) == 0 {
		t.Fatal(models, err)
	}
	for _, m := range models {
		t.Logf("model %s efforts=%v", m.ID, m.Efforts)
	}

	cwd := t.TempDir()
	if err := os.WriteFile(filepath.Join(cwd, "a.txt"), []byte("hello\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	run, err := a.Start(harness.RunRequest{Cwd: cwd, Model: "gemini-4-neon", Effort: "low", Text: "-- a.txt の hello の行の下に world の行を足して。返事は一言で"})
	if err != nil {
		t.Fatal(err)
	}
	events, done := collect(t, run)
	var sid, text string
	for _, ev := range events {
		if ev.SessionID != "" {
			sid = ev.SessionID
		}
		if ev.Part != nil && ev.Part.Kind == protocol.PartKindTool {
			t.Logf("tool %s %s %s", ev.Part.Name, ev.Part.Summary, ev.Part.State)
		}
		if ev.Part != nil && ev.Part.Kind == protocol.PartKindText {
			text += ev.Part.Text
		}
	}
	t.Logf("text=%q usage=%+v", text, done.Usage)
	if done.Status != protocol.ChatStatusCompleted || sid == "" || text == "" {
		t.Fatalf("done=%+v sid=%q", done, sid)
	}
	if b, _ := os.ReadFile(filepath.Join(cwd, "a.txt")); string(b) != "hello\nworld\n" {
		t.Fatalf("a.txt=%q", b)
	}
	if got, err := a.Resume(ctx, cwd); err != nil || got != sid {
		t.Fatalf("resume=%q err=%v sid=%q", got, err, sid)
	}

	run, err = a.Start(harness.RunRequest{Cwd: cwd, Model: "gemini-4-neon", Effort: "low", Compact: true, SessionID: sid})
	if err != nil {
		t.Fatal(err)
	}
	events, done = collect(t, run)
	if done.Status != protocol.ChatStatusCompleted {
		t.Fatalf("compact done=%+v", done)
	}
	for _, ev := range events {
		if ev.Part != nil && ev.Part.Kind == protocol.PartKindCompaction {
			t.Logf("compaction reason=%s", ev.Part.Reason)
		}
	}
}
