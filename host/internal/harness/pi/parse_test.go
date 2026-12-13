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
	if _, err := parseModels(`{"type":"response","command":"get_available_models","success":false,"error":"no auth"}`); err == nil || !strings.Contains(err.Error(), "no auth") {
		t.Fatal(err)
	}
}

func TestParseSigninStatus(t *testing.T) {
	st, err := parseSigninStatus(fixture(t, "available_models.json"))
	if err != nil {
		t.Fatal(err)
	}
	got := map[string]bool{}
	for _, s := range st {
		if s.Harness != protocol.HarnessKindPi {
			t.Fatal(s)
		}
		got[*s.Provider] = s.SignedIn
	}
	if !got["google"] || !got["opencode-go"] || got["anthropic"] {
		t.Fatal(got)
	}
	if _, ok := got["xai"]; !ok {
		t.Fatal("known providers are always listed")
	}
	for i := 1; i < len(st); i++ {
		if *st[i-1].Provider > *st[i].Provider {
			t.Fatal("sorted")
		}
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
