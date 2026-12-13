package claudecode

import (
	"context"
	"os"
	"path/filepath"
	"testing"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

// 本物の claude で確かめる。REMORU_LIVE_CLAUDE=1 のときだけ動く（haiku で 1 往復と要約をする）。
func TestLiveClaudeCode(t *testing.T) {
	if os.Getenv("REMORU_LIVE_CLAUDE") != "1" {
		t.Skip("REMORU_LIVE_CLAUDE=1 のときだけ")
	}
	c := New()
	ctx := context.Background()
	prov, err := c.Providers(ctx)
	if err != nil {
		t.Fatal(err)
	}
	t.Logf("providers=%+v", prov.Providers)

	cwd := t.TempDir()
	if err := os.WriteFile(filepath.Join(cwd, "a.txt"), []byte("hello\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	run, err := c.Start(harness.RunRequest{Cwd: cwd, Model: "haiku", Text: "Edit ツールで a.txt の hello の行の下に world の行を足して。返事は一言で"})
	if err != nil {
		t.Fatal(err)
	}
	events, done := collect(t, run)
	var sid string
	var edits int
	for _, ev := range events {
		if ev.SessionID != "" {
			sid = ev.SessionID
		}
		if ev.Part != nil && ev.Part.Kind == protocol.PartKindTool {
			t.Logf("tool %s %s %s", ev.Part.Name, ev.Part.Summary, ev.Part.State)
		}
		if ev.Part != nil && ev.Part.Kind == protocol.PartKindFileEdit {
			edits++
			t.Logf("file_edit %s +%d -%d", ev.Part.Path, ev.Part.Added, ev.Part.Removed)
		}
	}
	if done.Status != protocol.ChatStatusCompleted || sid == "" || edits == 0 {
		t.Fatalf("done=%+v sid=%q edits=%d events=%d", done, sid, edits, len(events))
	}
	if got, err := c.Resume(ctx, cwd); err != nil || got != sid {
		t.Fatalf("resume=%q err=%v sid=%q", got, err, sid)
	}

	run, err = c.Start(harness.RunRequest{Cwd: cwd, Model: "haiku", Compact: true, SessionID: sid})
	if err != nil {
		t.Fatal(err)
	}
	events, done = collect(t, run)
	if done.Status != protocol.ChatStatusCompleted {
		t.Fatalf("compact done=%+v", done)
	}
	for _, ev := range events {
		if ev.Part != nil && ev.Part.Kind == protocol.PartKindCompaction {
			t.Logf("compaction before=%v after=%v summary=%d 文字", ptr(ev.Part.TokensBefore), ptr(ev.Part.TokensAfter), len([]rune(ev.Part.Summary)))
		}
	}
}

func ptr(v *uint64) any {
	if v == nil {
		return nil
	}
	return *v
}
