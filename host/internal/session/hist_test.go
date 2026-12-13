package session

import (
	"context"
	"encoding/json/v2"
	"strings"
	"testing"
	"time"

	"github.com/itiwoja/remoru/host/internal/dispatch/dispatchtest"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

func TestFormatTime(t *testing.T) {
	for ms, want := range map[int64]string{
		0:             "1970-01-01T00:00:00Z",
		1767225600000: "2026-01-01T00:00:00Z",
		1767225600123: "2026-01-01T00:00:00.123Z",
		951782400000:  "2000-02-29T00:00:00Z",
	} {
		if got := formatTime(ms); got != want {
			t.Errorf("%d: %s", ms, got)
		}
	}
}

func appendChat(t *testing.T, f *fixture, role protocol.HistRole, content string) store.Message {
	t.Helper()
	pi := protocol.HarnessKindPi
	m, err := f.dc.Store.AppendMessage(context.Background(), f.sid, store.NewMessage{
		Role: role, Kind: protocol.HistKindChat, Content: content, Harness: &pi,
		Status: protocol.HistStatusComplete, CreatedAt: 1767225600000,
	})
	if err != nil {
		t.Fatal(err)
	}
	return m
}

func seqsOf(r protocol.HistLoadResponse) []uint64 {
	var out []uint64
	for _, m := range r.Messages {
		out = append(out, m.Seq)
	}
	return out
}

func TestHistLoadReturnsLatest500NewestFirst(t *testing.T) {
	f := newFixture(t)
	empty := f.histLoad()
	if len(empty.Messages) != 0 || empty.OldestSeq != nil || empty.HasMore {
		t.Fatalf("%+v", empty)
	}
	for i := range 501 {
		appendChat(t, f, protocol.HistRoleUser, "m"+itoa(i))
	}
	start := time.Now()
	r := f.histLoad()
	if time.Since(start) > 2*time.Second {
		t.Fatal("hist.load of 500 messages should finish within 2s")
	}
	s := seqsOf(r)
	if len(s) != 500 || s[0] != 501 || s[499] != 2 || *r.OldestSeq != 2 || !r.HasMore {
		t.Fatalf("len=%d first=%d oldest=%v more=%v", len(s), s[0], *r.OldestSeq, r.HasMore)
	}
	if r.Messages[0].CreatedAt != "2026-01-01T00:00:00Z" {
		t.Fatal(r.Messages[0].CreatedAt)
	}
}

func TestHistMorePaginatesBeforeSeq(t *testing.T) {
	f := newFixture(t)
	for i := range 10 {
		appendChat(t, f, protocol.HistRoleUser, itoa(i))
	}
	more := func(before, limit uint64) protocol.HistLoadResponse {
		t.Helper()
		r := f.do("hist.more", protocol.HistMore{SessionID: f.sid, BeforeSeq: before, Limit: limit})
		if r.Error != nil {
			t.Fatal(r.Error)
		}
		return dispatchtest.Decode[protocol.HistLoadResponse](t, r)
	}
	r := more(8, 3)
	if s := seqsOf(r); len(s) != 3 || s[0] != 7 || s[2] != 5 || *r.OldestSeq != 5 || !r.HasMore {
		t.Fatalf("%v %+v", s, r)
	}
	r = more(3, 10)
	if s := seqsOf(r); len(s) != 2 || s[1] != 1 || r.HasMore {
		t.Fatalf("%v", s)
	}
	// 末端は空で hasMore=false（SEQ_TOO_OLD は返さない）
	if r = more(1, 10); len(r.Messages) != 0 || r.HasMore || r.OldestSeq != nil {
		t.Fatalf("%+v", r)
	}
	// ジャーナルを全部消しても読める
	if _, err := f.dc.Store.PruneJournal(context.Background(), time.Now().Add(30*24*time.Hour).UnixMilli()); err != nil {
		t.Fatal(err)
	}
	if r = more(11, 1000); len(r.Messages) != 10 {
		t.Fatal(len(r.Messages))
	}
	if r := f.do("hist.more", protocol.HistMore{SessionID: f.sid, BeforeSeq: 5, Limit: 0}); r.Error == nil || r.Error.Code != protocol.ErrorCodeInvalidParam {
		t.Fatal(r.Error)
	}
	for _, typ := range []string{"hist.load", "hist.more"} {
		if r := f.do(typ, protocol.HistMore{SessionID: "01NONE", BeforeSeq: 5, Limit: 1}); r.Error == nil || r.Error.Code != protocol.ErrorCodeNotFound {
			t.Fatal(typ, r.Error)
		}
	}
}

func TestHistPartsOnlyOnAssistantChat(t *testing.T) {
	f := newFixture(t)
	ctx := context.Background()
	appendChat(t, f, protocol.HistRoleUser, "q")
	a := appendChat(t, f, protocol.HistRoleAssistant, "")
	empty := appendChat(t, f, protocol.HistRoleAssistant, "")
	f.dc.Store.AppendPart(ctx, f.sid, a.Seq, protocol.Part{Kind: protocol.PartKindText, Text: "答え"})
	f.dc.Store.AppendMessage(ctx, f.sid, store.NewMessage{Role: protocol.HistRoleUser, Kind: protocol.HistKindShell, Content: "ls", Status: protocol.HistStatusComplete})
	r := f.do("hist.load", protocol.HistLoad{SessionID: f.sid})
	// JSON の形で確かめる（null と [] を区別する）
	var raw struct {
		Messages []map[string]any `json:"messages"`
	}
	if err := json.Unmarshal(r.Data, &raw); err != nil {
		t.Fatal(err)
	}
	want := map[float64]string{4: "null", float64(empty.Seq): "[]", float64(a.Seq): `[{"kind":"text","text":"答え"}]`, 1: "null"}
	for _, m := range raw.Messages {
		b, _ := json.Marshal(m["parts"], json.Deterministic(true)) // map のキーを並べて出す
		if string(b) != want[m["seq"].(float64)] {
			t.Errorf("seq %v: %s", m["seq"], b)
		}
	}
	shell := dispatchtest.Decode[protocol.HistLoadResponse](t, r).Messages[0]
	if shell.Kind != protocol.HistKindShell || *shell.OutputBytes != 0 || *shell.OutputTruncated {
		t.Fatalf("%+v", shell)
	}
}

func TestHistPageIsSplitByJSONSize(t *testing.T) {
	f := newFixture(t)
	f.hist.pageBytes = 64 << 10
	// `"` はエスケープで 2 倍になる。1 件が約 20KB の JSON になる
	for range 5 {
		appendChat(t, f, protocol.HistRoleUser, strings.Repeat(`"`, 10<<10))
	}
	r := f.histLoad()
	if s := seqsOf(r); len(s) != 3 || s[0] != 5 || *r.OldestSeq != 3 || !r.HasMore {
		t.Fatalf("%v more=%v", s, r.HasMore)
	}
	if b, _ := json.Marshal(r); len(b) > f.hist.pageBytes {
		t.Fatal(len(b))
	}
	r2 := f.do("hist.more", protocol.HistMore{SessionID: f.sid, BeforeSeq: 3, Limit: 500})
	if s := seqsOf(dispatchtest.Decode[protocol.HistLoadResponse](t, r2)); len(s) != 2 || s[0] != 2 {
		t.Fatal(s)
	}
}

func TestHistOversizedMessageBecomesPreviewAndStoreKeepsOriginal(t *testing.T) {
	f := newFixture(t)
	// プレビュー（約 12KB）2 件は入らない大きさ
	f.hist.pageBytes = 20 << 10
	ctx := context.Background()
	big := strings.Repeat("あ", 100<<10)
	appendChat(t, f, protocol.HistRoleUser, big)
	a := appendChat(t, f, protocol.HistRoleAssistant, "")
	f.dc.Store.AppendPart(ctx, f.sid, a.Seq, protocol.Part{Kind: protocol.PartKindText, Text: big})
	f.dc.Store.AppendPart(ctx, f.sid, a.Seq, protocol.Part{Kind: protocol.PartKindTool, ToolID: "t", Name: "bash", Summary: "ls", State: protocol.ToolStateDone})
	r := f.histLoad()
	if len(r.Messages) != 1 || !r.HasMore || *r.OldestSeq != 2 {
		t.Fatalf("%v more=%v", seqsOf(r), r.HasMore)
	}
	m := r.Messages[0]
	if len(m.Parts) != 1 || !strings.HasPrefix(m.Parts[0].Text, histPreviewNotice+"\n") || len([]rune(m.Parts[0].Text)) != len([]rune(histPreviewNotice))+1+histPreviewChars {
		t.Fatalf("preview part: %d runes", len([]rune(m.Parts[0].Text)))
	}
	if m.Model != nil || m.Effort != nil || *m.Harness != protocol.HarnessKindPi {
		t.Fatalf("%+v", m)
	}
	r2 := f.do("hist.more", protocol.HistMore{SessionID: f.sid, BeforeSeq: 2, Limit: 10})
	u := dispatchtest.Decode[protocol.HistLoadResponse](t, r2).Messages[0]
	if !strings.HasPrefix(u.Content, histPreviewNotice) || u.Parts != nil {
		t.Fatal("user content should be a preview")
	}
	// ストアの元のデータは変えない
	if m, _ := f.dc.Store.GetMessage(ctx, f.sid, 1); m.Content != big {
		t.Fatal("original content must be kept")
	}
	if parts, _ := f.dc.Store.ListParts(ctx, f.sid, a.Seq); len(parts) != 2 || parts[0].Part.Text != big {
		t.Fatal("original parts must be kept")
	}
}

func itoa(n int) string {
	if n == 0 {
		return "0"
	}
	var b []byte
	for ; n > 0; n /= 10 {
		b = append([]byte{byte('0' + n%10)}, b...)
	}
	return string(b)
}
