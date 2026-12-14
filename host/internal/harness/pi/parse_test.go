package pi

import (
	"os"
	"reflect"
	"strings"
	"testing"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

func fixture(t *testing.T, name string) string {
	t.Helper()
	b, err := os.ReadFile("testdata/" + name)
	if err != nil {
		t.Fatal(err)
	}
	return string(b)
}

func replay(t *testing.T, text string) ([]harness.Event, harness.Done) {
	t.Helper()
	p := newParser()
	var events []harness.Event
	var done *harness.Done
	for line := range strings.Lines(text) {
		r, err := p.feed(strings.TrimRight(line, "\n"))
		if err != nil {
			t.Fatal(err)
		}
		events = append(events, r.events...)
		if r.done != nil {
			if done != nil {
				t.Fatal("done twice")
			}
			done = r.done
		}
	}
	if done == nil {
		t.Fatal("no done")
	}
	return events, *done
}

func textEv(s string) harness.Event { return part(protocol.Part{Kind: protocol.PartKindText, Text: s}) }
func toolEv(id, name, summary string, st protocol.ToolState) harness.Event {
	return part(protocol.Part{Kind: protocol.PartKindTool, ToolID: id, Name: name, Summary: summary, State: st})
}

func TestParseTextOnlyFixture(t *testing.T) {
	events, done := replay(t, fixture(t, "text_only.jsonl"))
	want := []harness.Event{{SessionID: "01a23578-d129-72b2-b841-c4ef17f9b0be"}, textEv("こんにちは")}
	if !reflect.DeepEqual(events, want) {
		t.Fatalf("%+v", events)
	}
	if done.Status != protocol.ChatStatusCompleted || done.Error != nil || *done.Usage != (protocol.Usage{Input: 1448, Output: 1}) {
		t.Fatalf("%+v", done)
	}
}

func TestParseToolAndEditFixture(t *testing.T) {
	events, done := replay(t, fixture(t, "tool_and_edit.jsonl"))
	want := []harness.Event{
		{SessionID: "01a23578-d76f-772d-92e5-f4c9c39c9b2e"},
		toolEv("call_7028258128255708286", "write", "README.md", protocol.ToolStateRunning),
		toolEv("call_7028258128255708286", "write", "README.md", protocol.ToolStateDone),
		toolEv("call_4845915894679111788", "edit", "README.md", protocol.ToolStateRunning),
		toolEv("call_4845915894679111788", "edit", "README.md", protocol.ToolStateDone),
		part(protocol.Part{Kind: protocol.PartKindFileEdit, Path: "README.md", Added: 1, Removed: 1}),
		textEv("完了"),
	}
	if !reflect.DeepEqual(events, want) {
		t.Fatalf("%+v", events)
	}
	// 3 ターン分（1479+1519+1578、23+35+1）を足す
	if done.Status != protocol.ChatStatusCompleted || *done.Usage != (protocol.Usage{Input: 4576, Output: 59}) {
		t.Fatalf("%+v", done)
	}
}

func TestParseAvailableModelsFixture(t *testing.T) {
	models, err := parseModels(fixture(t, "available_models.json"))
	if err != nil {
		t.Fatal(err)
	}
	type m struct {
		id      string
		efforts string
		def     string
	}
	var got []m
	for _, x := range models {
		got = append(got, m{x.ID, strings.Join(x.Efforts, ","), *x.DefaultEffort})
	}
	if models[0].Name != "Gemini 2.5 Flash" {
		t.Fatal(models[0].Name)
	}
	want := []m{
		// thinkingLevelMap なし・reasoning → off〜high
		{"google/gemini-2.5-flash", "off,minimal,low,medium,high", "medium"},
		// off・xhigh・max が null
		{"google/gemini-3-flash-preview", "minimal,low,medium,high", "medium"},
		{"google/gemini-3.1-pro-preview", "low,medium,high", "medium"},
		// xhigh・max あり
		{"openai-codex/gpt-5.6-luna", "off,minimal,low,medium,high,xhigh,max", "medium"},
		// max だけ → 既定も max に寄せる
		{"opencode-go/kimi-k3", "max", "max"},
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("%+v", got)
	}
}

func TestParseModelsNonReasoningAndNonChat(t *testing.T) {
	models, err := parseModels(`{"id":"req-1","type":"response","command":"get_available_models","success":true,"data":{"models":[
		{"id":"fast-model","provider":"openai","reasoning":false,"type":"chat"},
		{"id":"img-gen","provider":"google","reasoning":false,"type":"image"}]}}`)
	if err != nil || len(models) != 1 || models[0].ID != "openai/fast-model" || len(models[0].Efforts) != 0 || models[0].DefaultEffort != nil {
		t.Fatal(models, err)
	}
	if models[0].Efforts == nil {
		t.Fatal("efforts must be [] not null")
	}
	if models[0].Name != "fast-model" {
		t.Fatal(models[0].Name)
	}
	// 同じ名前のモデルが複数のプロバイダーにあれば、プロバイダーを添える
	dup, err := parseModels(`{"type":"response","command":"get_available_models","success":true,"data":{"models":[
		{"id":"claude-opus-5-5","name":"Claude Opus 5.5","provider":"anthropic","type":"chat"},
		{"id":"anthropic/claude-opus-5-5","name":"Claude Opus 5.5","provider":"openrouter","type":"chat"},
		{"id":"gpt-6","name":"GPT-6","provider":"openai","type":"chat"}]}}`)
	if err != nil {
		t.Fatal(err)
	}
	var names []string
	for _, x := range dup {
		names = append(names, x.Name)
	}
	if strings.Join(names, "|") != "Claude Opus 5.5 (anthropic)|Claude Opus 5.5 (openrouter)|GPT-6" {
		t.Fatal(names)
	}
	if _, err := parseModels(`{"type":"response","command":"get_available_models","success":false,"error":"no auth"}`); err == nil || !strings.Contains(err.Error(), "no auth") {
		t.Fatal(err)
	}
}

func TestBuildRunArgs(t *testing.T) {
	got := buildRunArgs(harness.RunRequest{Cwd: "/tmp", Model: "google/x", Effort: "high", Text: "hi", SessionID: "sess-123"})
	if strings.Join(got, " ") != "--mode rpc --model google/x --thinking high --session-id sess-123" {
		t.Fatal(got)
	}
	if strings.Join(buildRunArgs(harness.RunRequest{}), " ") != "--mode rpc" {
		t.Fatal()
	}
}

func TestErrorAndAbortedCompletions(t *testing.T) {
	p := newParser()
	p.feed(`{"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"認証に失敗しました","usage":{"input":10,"output":0}}}`)
	r, _ := p.feed(`{"type":"agent_settled","aborted":false}`)
	if r.done.Status != protocol.ChatStatusFailed || r.done.Error.Code != protocol.ErrorCodeHarnessUnavailable || r.done.Error.Message != "認証に失敗しました" {
		t.Fatalf("%+v", r.done)
	}
	r, _ = newParser().feed(`{"type":"agent_settled","aborted":true}`)
	if r.done.Status != protocol.ChatStatusAborted {
		t.Fatal(r.done)
	}
	// 自動の再試行が最後に失敗した
	p = newParser()
	p.feed(`{"type":"auto_retry_end","success":false,"finalError":"rate limited"}`)
	r, _ = p.feed(`{"type":"agent_settled"}`)
	if r.done.Error == nil || r.done.Error.Message != "rate limited" {
		t.Fatal(r.done)
	}
	// id の無い parse エラーは失敗で終わる
	r, _ = newParser().feed(`{"type":"response","command":"parse","success":false,"error":"bad json"}`)
	if r.done == nil || r.done.Error.Message != "bad json" {
		t.Fatal(r)
	}
	// prompt が受け付けられなかった
	r, _ = newParser().feed(`{"id":"remoru-prompt","type":"response","command":"prompt","success":false}`)
	if r.done == nil || r.done.Error.Message != "プロンプトの受付に失敗しました" {
		t.Fatal(r)
	}
	if _, err := newParser().feed(`{"no":"type"}`); err == nil {
		t.Fatal("type is required")
	}
	if _, err := newParser().feed(`not json`); err == nil {
		t.Fatal()
	}
}

func TestParserIgnoresMismatchedResponses(t *testing.T) {
	p := newParser()
	for _, line := range []string{
		`{"id":"unrelated","type":"response","command":"get_state","success":true,"data":{"sessionId":"wrong-sid"}}`,
		`{"id":"unrelated","type":"response","command":"prompt","success":true,"data":{"disposition":"handled"}}`,
		`{"id":"remoru-state","type":"response","command":"prompt","success":true,"data":{"disposition":"handled"}}`,
		`{"type":"response","command":"get_state","success":true,"data":{"sessionId":"no-id-sid"}}`,
		`{"id":"unrelated","type":"response","command":"parse","success":false,"error":"x"}`,
	} {
		if r, _ := p.feed(line); len(r.events) != 0 || r.done != nil {
			t.Fatal(line)
		}
	}
	r, _ := p.feed(`{"id":"remoru-state","type":"response","command":"get_state","success":true,"data":{"sessionId":"right-sid"}}`)
	if len(r.events) != 1 || r.events[0].SessionID != "right-sid" {
		t.Fatal(r)
	}
	r, _ = p.feed(`{"id":"remoru-prompt","type":"response","command":"prompt","success":true,"data":{"disposition":"handled"}}`)
	if r.done == nil || r.done.Status != protocol.ChatStatusCompleted {
		t.Fatal(r)
	}
}

func TestToolSummaryAndPatchPath(t *testing.T) {
	p := newParser()
	long := strings.Repeat("x", 200)
	r, _ := p.feed(`{"type":"tool_execution_start","toolCallId":"t1","toolName":"bash","args":{"command":"  ` + long + `  "}}`)
	if s := r.events[0].Part.Summary; len([]rune(s)) != 121 || !strings.HasSuffix(s, "…") {
		t.Fatal(s)
	}
	// path が引数に無ければ patch の +++ から取る。失敗したら file_edit を出さない
	r, _ = p.feed(`{"type":"tool_execution_end","toolCallId":"t1","toolName":"bash","isError":false,"result":{"details":{"patch":"--- a/x.go\n+++ b/src/x.go\n@@ -1 +1,2 @@\n-a\n+b\n+c\n"}}}`)
	if len(r.events) != 2 || r.events[1].Part.Path != "src/x.go" || r.events[1].Part.Added != 2 || r.events[1].Part.Removed != 1 {
		t.Fatalf("%+v", r.events)
	}
	r, _ = p.feed(`{"type":"tool_execution_end","toolCallId":"t2","toolName":"edit","isError":true,"result":{"details":{"patch":"+++ b/y\n@@\n+a\n"}}}`)
	if len(r.events) != 1 || r.events[0].Part.State != protocol.ToolStateFailed {
		t.Fatalf("%+v", r.events)
	}
}

func TestParseCompactRun(t *testing.T) {
	p := newCompactParser()
	var events []harness.Event
	var done *harness.Done
	for _, line := range []string{
		`{"id":"remoru-state","type":"response","command":"get_state","success":true,"data":{"sessionId":"s-1"}}`,
		`{"type":"compaction_start","reason":"manual"}`,
		`{"type":"compaction_end","reason":"manual","result":{"summary":"これまでの要約","firstKeptEntryId":"e1","tokensBefore":150000,"estimatedTokensAfter":32000.4,"usage":{"input":30000,"output":1200}},"aborted":false,"willRetry":false}`,
		`{"id":"remoru-compact","type":"response","command":"compact","success":true,"data":{"summary":"これまでの要約","tokensBefore":150000,"estimatedTokensAfter":32000.4,"usage":{"input":30000,"output":1200}}}`,
	} {
		r, err := p.feed(line)
		if err != nil {
			t.Fatal(err)
		}
		events = append(events, r.events...)
		if r.done != nil {
			done = r.done
		}
	}
	before, after := uint64(150000), uint64(32000)
	want := []harness.Event{{SessionID: "s-1"}, part(protocol.Part{Kind: protocol.PartKindCompaction, Reason: protocol.CompactionManual, Summary: "これまでの要約", TokensBefore: &before, TokensAfter: &after})}
	if !reflect.DeepEqual(events, want) {
		t.Fatalf("%+v", events)
	}
	// 使った分は compaction_end の分だけ数える（応答と二重に数えない）
	if done == nil || done.Status != protocol.ChatStatusCompleted || done.Usage == nil || done.Usage.Input != 30000 || done.Usage.Output != 1200 {
		t.Fatalf("%+v", done)
	}
}

func TestParseCompactFailureAndAbort(t *testing.T) {
	r, _ := newCompactParser().feed(`{"id":"remoru-compact","type":"response","command":"compact","success":false,"error":"Nothing to compact"}`)
	if r.done == nil || r.done.Status != protocol.ChatStatusFailed || r.done.Error.Message != "Nothing to compact" {
		t.Fatalf("%+v", r)
	}
	// 応答に要約だけがあれば（イベントが来なくても）パートにする
	r, _ = newCompactParser().feed(`{"id":"remoru-compact","type":"response","command":"compact","success":true,"data":{"summary":"s"}}`)
	if len(r.events) != 1 || r.events[0].Part.Kind != protocol.PartKindCompaction || r.events[0].Part.TokensBefore != nil || r.done.Status != protocol.ChatStatusCompleted {
		t.Fatalf("%+v", r)
	}
	// 失敗した compaction_end（result なし）はパートにしない
	r, _ = newCompactParser().feed(`{"type":"compaction_end","reason":"manual","aborted":true}`)
	if len(r.events) != 0 || r.done != nil {
		t.Fatalf("%+v", r)
	}
}

func TestParseAutoCompactionDuringRun(t *testing.T) {
	p := newParser()
	r, err := p.feed(`{"type":"compaction_end","reason":"overflow","result":{"summary":"自動の要約","tokensBefore":200000},"aborted":false,"willRetry":true}`)
	if err != nil || len(r.events) != 1 {
		t.Fatal(r, err)
	}
	pt := r.events[0].Part
	if pt.Reason != protocol.CompactionOverflow || pt.Summary != "自動の要約" || *pt.TokensBefore != 200000 || pt.TokensAfter != nil {
		t.Fatalf("%+v", pt)
	}
	// 要約だけの実行でなければ compact の応答は待たない
	if r, _ := p.feed(`{"id":"remoru-compact","type":"response","command":"compact","success":true,"data":{}}`); r.done != nil || len(r.events) != 0 {
		t.Fatalf("%+v", r)
	}
}

// 別の contentIndex・別の応答の本文は空行で区切る（1 つの段落にくっつけない）
func TestParseTextBlocksSeparated(t *testing.T) {
	p := newParser()
	delta := func(idx, d string) string {
		return `{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":` + idx + `,"delta":"` + d + `"}}`
	}
	var text string
	for _, line := range []string{
		delta("0", "調べま"), delta("0", "す。"), delta("2", "見つけました。"),
		`{"type":"message_end","message":{"role":"assistant","content":[]}}`,
		delta("0", "直しました。"),
	} {
		r, err := p.feed(line)
		if err != nil {
			t.Fatal(err)
		}
		for _, ev := range r.events {
			if ev.Part != nil && ev.Part.Kind == protocol.PartKindText {
				text += ev.Part.Text
			}
		}
	}
	if want := "調べます。\n\n見つけました。\n\n直しました。"; text != want {
		t.Fatalf("got %q, want %q", text, want)
	}
}
