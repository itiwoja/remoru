package antigravity

import (
	"context"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

func feedAll(t *testing.T, p *parser, lines ...string) ([]harness.Event, *harness.Done) {
	t.Helper()
	var events []harness.Event
	for _, l := range lines {
		res, err := p.feed(l)
		if err != nil {
			t.Fatalf("%s: %v", l, err)
		}
		events = append(events, res.events...)
		if res.done != nil {
			return events, res.done
		}
	}
	return events, nil
}

func describe(events []harness.Event) []string {
	var got []string
	for _, ev := range events {
		if ev.SessionID != "" {
			got = append(got, "sid:"+ev.SessionID)
			continue
		}
		pt := ev.Part
		switch pt.Kind {
		case protocol.PartKindText:
			got = append(got, "text:"+pt.Text)
		case protocol.PartKindTool:
			got = append(got, "tool:"+pt.ToolID+":"+pt.Name+":"+pt.Summary+":"+string(pt.State))
		case protocol.PartKindCompaction:
			got = append(got, "compaction:"+string(pt.Reason))
		}
	}
	return got
}

func TestParseRun(t *testing.T) {
	p := newParser("/w", false)
	events, done := feedAll(t, p,
		`{"event":"init","conversation_id":"c-1","init":{"model":"gemini-4-neon-low","cwd":"/w"}}`,
		`{"event":"step_update","step_update":{"conversation_id":"c-1","step_index":0,"state":"DONE","step_type":"user_input"}}`,
		`{"event":"step_update","step_update":{"conversation_id":"c-1","step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/w/a.txt"}}}}`,
		`{"event":"step_update","step_update":{"conversation_id":"c-1","step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/w/a.txt"}}}}`,
		`{"event":"step_update","step_update":{"conversation_id":"c-1","step_index":2,"state":"DONE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/w/a.txt"},"output":"1 lines"}}}`,
		`{"event":"step_update","step_update":{"conversation_id":"c-1","step_index":4,"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"parameters":{"CommandLine":"false"}}}}`,
		`{"event":"step_update","step_update":{"conversation_id":"c-1","step_index":4,"state":"ERROR","step_type":"tool","tool_name":"run_command","tool_info":{"parameters":{"CommandLine":"false"}}}}`,
		`{"event":"step_update","step_update":{"conversation_id":"c-1","step_index":5,"state":"ACTIVE","step_type":"agent_response","text_delta":"完了しました。"}}`,
		`{"event":"step_update","step_update":{"conversation_id":"c-1","step_index":5,"state":"DONE","step_type":"agent_response","text_delta":"\n","usage":{"input_tokens":1}}}`,
		`{"event":"result","result":{"conversation_id":"c-1","status":"SUCCESS","response":"完了しました。\n","usage":{"input_tokens":16,"output_tokens":2,"thinking_tokens":1,"cache_read_tokens":4}}}`,
	)
	if done == nil || done.Status != protocol.ChatStatusCompleted || done.Usage == nil || done.Usage.Input != 20 || done.Usage.Output != 2 {
		t.Fatalf("%+v", done)
	}
	want := []string{
		"sid:c-1",
		"tool:step-2:read_file:a.txt:running", "tool:step-2:read_file:a.txt:done",
		"tool:step-4:run_command:false:running", "tool:step-4:run_command:false:failed",
		"text:完了しました。", "text:\n",
	}
	if got := describe(events); !slices.Equal(got, want) {
		t.Fatalf("got  %q\nwant %q", got, want)
	}
}

func TestParseFailure(t *testing.T) {
	_, done := feedAll(t, newParser("", false), `{"event":"result","result":{"conversation_id":"","status":"ERROR","error":"invalid model selection"}}`)
	if done == nil || done.Status != protocol.ChatStatusFailed || done.Error.Message != "invalid model selection" {
		t.Fatalf("%+v", done)
	}
	_, done = feedAll(t, newParser("", false), `{"event":"result","result":{"status":"CANCELED"}}`)
	if done == nil || done.Status != protocol.ChatStatusAborted {
		t.Fatalf("%+v", done)
	}
	if d := newParser("", false).finishOnEOF("終了コード 1", "boom"); d.Status != protocol.ChatStatusFailed || !strings.Contains(d.Error.Message, "boom") {
		t.Fatal(d)
	}
}

func TestParseCompact(t *testing.T) {
	events, done := feedAll(t, newParser("/w", true),
		`{"event":"init","conversation_id":"c-1"}`,
		`{"event":"step_update","step_update":{"conversation_id":"c-1","step_index":7,"state":"DONE","step_type":"system_message"}}`,
		`{"event":"step_update","step_update":{"conversation_id":"c-1","step_index":8,"state":"DONE","step_type":"checkpoint"}}`,
		`{"event":"result","result":{"conversation_id":"c-1","status":"SUCCESS","response":""}}`,
	)
	if done == nil || done.Status != protocol.ChatStatusCompleted {
		t.Fatalf("%+v", done)
	}
	if got := describe(events); !slices.Equal(got, []string{"sid:c-1", "compaction:manual"}) {
		t.Fatal(got)
	}
	// 要約の段が来なければ失敗
	_, done = feedAll(t, newParser("/w", true), `{"event":"result","result":{"status":"SUCCESS"}}`)
	if done == nil || done.Status != protocol.ChatStatusFailed {
		t.Fatalf("%+v", done)
	}
	// 普通の実行の途中の要約は自動
	events, _ = feedAll(t, newParser("/w", false),
		`{"event":"step_update","step_update":{"step_index":3,"state":"DONE","step_type":"checkpoint"}}`,
		`{"event":"result","result":{"status":"SUCCESS"}}`,
	)
	if got := describe(events); !slices.Equal(got, []string{"compaction:threshold"}) {
		t.Fatal(got)
	}
}

func TestParseModels(t *testing.T) {
	out := "Fetching available models...\n" +
		"gemini-4-neon-high\tGemini 4 Neon (High)\n" +
		"gemini-4-neon-xhigh\tGemini 4 Neon (XHigh)\n" +
		"gemini-4-neon-medium\tGemini 4 Neon (Medium)\n" +
		"gemini-4-neon-low\tGemini 4 Neon (Low)\n" +
		"gemini-pro-orchestrator-neon\tOrchestrator (Neon)\n" +
		"claude-sonnet-5-5-low\tClaude Sonnet 5.5 (Low)\n" +
		"claude-sonnet-5-5-medium\tClaude Sonnet 5.5 (Medium)\n"
	got := parseModels(out)
	if len(got) != 3 {
		t.Fatalf("%+v", got)
	}
	if got[0].ID != "gemini-4-neon" || !slices.Equal(got[0].Efforts, []string{"low", "medium", "high", "xhigh"}) || *got[0].DefaultEffort != "high" {
		t.Fatalf("%+v", got[0])
	}
	if got[1].ID != "gemini-pro-orchestrator-neon" || len(got[1].Efforts) != 0 || got[1].DefaultEffort != nil {
		t.Fatalf("%+v", got[1])
	}
	if got[2].ID != "claude-sonnet-5-5" || *got[2].DefaultEffort != "medium" {
		t.Fatalf("%+v", got[2])
	}
	var names []string
	for _, m := range got {
		names = append(names, m.Name)
	}
	if !slices.Equal(names, []string{"Gemini 4 Neon", "Orchestrator (Neon)", "Claude Sonnet 5.5"}) {
		t.Fatal(names)
	}
	// 表示名の末尾が effort でなければそのまま
	if n := parseModels("x-high\tModel X\n")[0].Name; n != "Model X" {
		t.Fatal(n)
	}
}

func TestBuildRunArgsAndInput(t *testing.T) {
	j := strings.Join(buildRunArgs(harness.RunRequest{Model: "gemini-4-neon", Effort: "high", SessionID: "c-1"}), " ")
	for _, want := range []string{"--print= ", "--input-format stream-json", "--output-format stream-json", "--dangerously-skip-permissions", "--model gemini-4-neon", "--effort high", "--conversation c-1"} {
		if !strings.Contains(j, want) {
			t.Fatalf("%q に %q がありません", j, want)
		}
	}
	if s := string(inputLine("-- やること")); s != `{"event":"user","message":{"content":"-- やること"}}` {
		t.Fatal(s)
	}
	if s := promptText(harness.RunRequest{Compact: true, Instructions: " 短く "}); s != "/compact 短く" {
		t.Fatal(s)
	}
}

func TestCommandsAndResume(t *testing.T) {
	cfg, skills, data, cwd := t.TempDir(), t.TempDir(), t.TempDir(), t.TempDir()
	write := func(path, body string) {
		t.Helper()
		if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte(body), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	write(filepath.Join(cfg, "global_workflows", "deploy.md"), "---\ndescription: 出す\n---\n")
	write(filepath.Join(skills, "review", "SKILL.md"), "---\nname: review\ndescription: 見直す\n---\n")
	write(filepath.Join(cwd, ".agents", "workflows", "deploy.md"), "# プロジェクトの出し方\n")
	write(filepath.Join(cwd, ".agent", "workflows", "test.md"), "テストする\n")
	a := &Antigravity{ConfigDir: cfg, SkillsDir: skills, DataDir: data}
	got, err := a.Commands(context.Background(), cwd)
	if err != nil {
		t.Fatal(err)
	}
	want := []protocol.AiCommand{
		{Name: "deploy", Description: "プロジェクトの出し方", Source: "workflow"},
		{Name: "review", Description: "見直す", Source: "skill"},
		{Name: "test", Description: "テストする", Source: "workflow"},
	}
	if !slices.Equal(got, want) {
		t.Fatalf("%+v", got)
	}

	if _, err := a.Resume(context.Background(), cwd); harness.AsError(err).Kind != harness.KindNotFound {
		t.Fatal(err)
	}
	write(filepath.Join(data, "cache", "last_conversations.json"), `{"/elsewhere":"x","`+cwd+`":"c-9"}`)
	if id, err := a.Resume(context.Background(), cwd); err != nil || id != "c-9" {
		t.Fatal(id, err)
	}
}

func fakeAgy(t *testing.T, script string) *Antigravity {
	t.Helper()
	bin := filepath.Join(t.TempDir(), "agy")
	if err := os.WriteFile(bin, []byte("#!/bin/sh\n"+script), 0o755); err != nil {
		t.Fatal(err)
	}
	return &Antigravity{Command: bin}
}

func collect(t *testing.T, run *harness.Run) ([]harness.Event, harness.Done) {
	t.Helper()
	var events []harness.Event
	timeout := time.After(3 * time.Minute)
	for {
		select {
		case ev, ok := <-run.Events:
			if !ok {
				return events, <-run.Done
			}
			events = append(events, ev)
		case <-timeout:
			t.Fatal("終わりません")
		}
	}
}

func TestStartAndModels(t *testing.T) {
	a := fakeAgy(t, `if [ "$1" = models ]; then printf 'm-a-low\tA\nm-a-high\tA\n'; exit 0; fi
input=$(cat)
printf '%s\n' '{"event":"init","conversation_id":"c-9"}'
printf '{"event":"step_update","step_update":{"step_index":1,"state":"DONE","step_type":"agent_response","text_delta":"%s"}}\n' "$(printf '%s' "$input" | sed 's/"/\\"/g')"
printf '%s\n' '{"event":"result","result":{"status":"SUCCESS"}}'
`)
	ms, err := a.Models(context.Background())
	if err != nil || len(ms) != 1 || ms[0].ID != "m-a" {
		t.Fatal(ms, err)
	}
	run, err := a.Start(harness.RunRequest{Cwd: t.TempDir(), Text: "hi"})
	if err != nil {
		t.Fatal(err)
	}
	events, done := collect(t, run)
	if done.Status != protocol.ChatStatusCompleted || len(events) != 2 || events[0].SessionID != "c-9" {
		t.Fatalf("%+v %+v", events, done)
	}
	if txt := events[1].Part.Text; txt != `{"event":"user","message":{"content":"hi"}}` {
		t.Fatal(txt)
	}
	if _, err := (&Antigravity{Command: "remoru-no-such-agy"}).Models(context.Background()); harness.AsError(err).Kind != harness.KindCLINotFound {
		t.Fatal(err)
	}
}

func TestStartAbort(t *testing.T) {
	old := harness.AbortGrace
	harness.AbortGrace = 200 * time.Millisecond
	t.Cleanup(func() { harness.AbortGrace = old })
	a := fakeAgy(t, "cat >/dev/null\nprintf '%s\\n' '{\"event\":\"init\",\"conversation_id\":\"c-9\"}'\nsleep 30\n")
	run, err := a.Start(harness.RunRequest{Cwd: t.TempDir(), Text: "hi"})
	if err != nil {
		t.Fatal(err)
	}
	if ev := <-run.Events; ev.SessionID != "c-9" {
		t.Fatal(ev)
	}
	run.Abort()
	select {
	case d := <-run.Done:
		if d.Status != protocol.ChatStatusAborted {
			t.Fatal(d)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("中断で終わりません")
	}
}

func TestLogin(t *testing.T) {
	a := fakeAgy(t, `[ "$1 $2" = "login --no-browser" ] || exit 3
printf 'Open this URL in a browser to sign in with Google:\n\n  https://accounts.google.com/o/oauth2/auth?state=x\n\nPaste the authorization code (or full callback URL) and press Enter:\n'
read code
[ "$code" = good ] && { echo "Signed in."; exit 0; }
echo 'Error: token exchange failed: oauth2: "invalid_grant"' >&2; exit 1
`)
	for _, tc := range []struct {
		code, err string
	}{{"good", ""}, {"bad", `token exchange failed: oauth2: "invalid_grant"`}} {
		ch := make(chan protocol.AiLoginAnswer, 1)
		var steps []protocol.AiLoginStep
		err := a.Login(context.Background(), providerID, harness.LoginIO{
			Step: func(s protocol.AiLoginStep) {
				steps = append(steps, s)
				if s.Kind == protocol.AiLoginStepPrompt {
					ch <- protocol.AiLoginAnswer{PromptID: s.PromptID, Value: tc.code}
				}
			},
			Answers: ch,
		})
		if len(steps) != 2 || steps[0].URL != "https://accounts.google.com/o/oauth2/auth?state=x" {
			t.Fatalf("%+v", steps)
		}
		if tc.err == "" && err != nil || tc.err != "" && harness.AsError(err).Msg != tc.err {
			t.Fatal(tc.code, err)
		}
	}
}

func TestLogout(t *testing.T) {
	a := fakeAgy(t, `[ "$1" = logout ] && exit 0; echo nope; exit 1`)
	if err := a.DeleteProvider(context.Background(), providerID); err != nil {
		t.Fatal(err)
	}
}

// 別の step の本文は空行で区切る（1 つの段落にくっつけない）
func TestParseTextStepsSeparated(t *testing.T) {
	p := newParser("/w", false)
	resp := func(idx, d string) string {
		return `{"event":"step_update","step_update":{"conversation_id":"c-1","step_index":` + idx + `,"state":"ACTIVE","step_type":"agent_response","text_delta":"` + d + `"}}`
	}
	events, _ := feedAll(t, p, resp("1", "調べま"), resp("1", "す。"), resp("3", "直しました。"))
	if got, want := describe(events), []string{"sid:c-1", "text:調べま", "text:す。", "text:\n\n直しました。"}; !slices.Equal(got, want) {
		t.Fatalf("got  %q\nwant %q", got, want)
	}
}
