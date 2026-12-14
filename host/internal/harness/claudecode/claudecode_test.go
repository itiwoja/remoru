package claudecode

import (
	"context"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

// feedAll は行を順に読み、イベントと結果を返す。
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

func TestParseRun(t *testing.T) {
	p := newParser("/w", false)
	events, done := feedAll(t, p,
		`{"type":"system","subtype":"init","cwd":"/w","session_id":"s-1"}`,
		`{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"読みま"}},"session_id":"s-1","parent_tool_use_id":null}`,
		`{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{"}},"session_id":"s-1","parent_tool_use_id":null}`,
		`{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t-1","name":"Read","input":{"file_path":"/w/a.txt"}}]},"session_id":"s-1","parent_tool_use_id":null}`,
		`{"type":"user","message":{"role":"user","content":[{"tool_use_id":"t-1","type":"tool_result","content":"hello"}]},"parent_tool_use_id":null,"session_id":"s-1","tool_use_result":{"type":"text","file":{"filePath":"/w/a.txt"}}}`,
		`{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t-2","name":"Edit","input":{"file_path":"/w/b.txt"}}]},"session_id":"s-1","parent_tool_use_id":null}`,
		// サブエージェントの中の行は拾わない
		`{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"内側"}},"session_id":"s-1","parent_tool_use_id":"t-9"}`,
		`{"type":"user","message":{"role":"user","content":[{"tool_use_id":"t-2","type":"tool_result","content":"ok"}]},"parent_tool_use_id":null,"session_id":"s-1","tool_use_result":{"filePath":"/w/b.txt","oldString":"old","newString":"world","structuredPatch":[{"lines":[" hello","+world","-old"]}]}}`,
		`{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t-3","name":"Write","input":{"file_path":"/w/c.txt"}}]},"session_id":"s-1","parent_tool_use_id":null}`,
		`{"type":"user","message":{"role":"user","content":[{"tool_use_id":"t-3","type":"tool_result","content":"ok"}]},"parent_tool_use_id":null,"session_id":"s-1","tool_use_result":{"type":"create","filePath":"/w/c.txt","content":"a\nb"}}`,
		`{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t-4","name":"Bash","input":{"command":"false"}}]},"session_id":"s-1","parent_tool_use_id":null}`,
		`{"type":"user","message":{"role":"user","content":[{"tool_use_id":"t-4","type":"tool_result","content":"exit 1","is_error":true}]},"parent_tool_use_id":null,"session_id":"s-1"}`,
		`{"type":"result","subtype":"success","is_error":false,"session_id":"s-1","usage":{"input_tokens":6,"cache_creation_input_tokens":10,"cache_read_input_tokens":4,"output_tokens":7}}`,
	)
	if done == nil || done.Status != protocol.ChatStatusCompleted || done.Usage == nil || done.Usage.Input != 20 || done.Usage.Output != 7 {
		t.Fatalf("done = %+v", done)
	}
	if events[0].SessionID != "s-1" {
		t.Fatal(events[0])
	}
	var got []string
	for _, ev := range events[1:] {
		pt := ev.Part
		switch pt.Kind {
		case protocol.PartKindText:
			got = append(got, "text:"+pt.Text)
		case protocol.PartKindTool:
			got = append(got, "tool:"+pt.ToolID+":"+pt.Name+":"+pt.Summary+":"+string(pt.State))
		case protocol.PartKindFileEdit:
			got = append(got, "edit:"+pt.Path+":"+strconv.FormatUint(pt.Added, 10)+":"+strconv.FormatUint(pt.Removed, 10))
		}
	}
	want := []string{
		"text:読みま",
		"tool:t-1:Read:a.txt:running", "tool:t-1:Read:a.txt:done",
		"tool:t-2:Edit:b.txt:running", "tool:t-2:Edit:b.txt:done", "edit:b.txt:1:1",
		"tool:t-3:Write:c.txt:running", "tool:t-3:Write:c.txt:done", "edit:c.txt:2:0",
		"tool:t-4:Bash:false:running", "tool:t-4:Bash:false:failed",
	}
	if !slices.Equal(got, want) {
		t.Fatalf("got  %q\nwant %q", got, want)
	}
}

func TestParseFailedResult(t *testing.T) {
	p := newParser("/w", false)
	_, done := feedAll(t, p, `{"type":"result","subtype":"success","is_error":true,"result":"Not logged in","session_id":"s-1"}`)
	if done == nil || done.Status != protocol.ChatStatusFailed || done.Error.Message != "Not logged in" {
		t.Fatalf("%+v", done)
	}
	p = newParser("/w", false)
	_, done = feedAll(t, p, `{"type":"result","subtype":"error_max_turns","is_error":false}`)
	if done == nil || done.Status != protocol.ChatStatusFailed || !strings.Contains(done.Error.Message, "error_max_turns") {
		t.Fatalf("%+v", done)
	}
	if d := newParser("", false).finishOnEOF("終了コード 1", "boom"); d.Status != protocol.ChatStatusFailed || !strings.Contains(d.Error.Message, "boom") {
		t.Fatal(d)
	}
}

func TestParseCompact(t *testing.T) {
	p := newParser("/w", true)
	events, done := feedAll(t, p,
		`{"type":"system","subtype":"status","status":"compacting","session_id":"s-1"}`,
		`{"type":"system","subtype":"compact_boundary","session_id":"s-1","compact_metadata":{"trigger":"manual","pre_tokens":36524,"post_tokens":8154}}`,
		`{"type":"user","message":{"role":"user","content":"This session is being continued from a previous conversation that ran out of context.\n\nSummary:\n1. まとめ\n"},"session_id":"s-1","parent_tool_use_id":null}`,
		`{"type":"user","message":{"role":"user","content":"<local-command-stdout>Compacted </local-command-stdout>"},"session_id":"s-1","parent_tool_use_id":null,"isReplay":true}`,
		`{"type":"result","subtype":"success","is_error":false,"session_id":"s-1","usage":{"input_tokens":0,"output_tokens":0}}`,
	)
	if done == nil || done.Status != protocol.ChatStatusCompleted {
		t.Fatalf("%+v", done)
	}
	if len(events) != 2 || events[1].Part == nil {
		t.Fatalf("%+v", events)
	}
	pt := events[1].Part
	if pt.Kind != protocol.PartKindCompaction || pt.Reason != protocol.CompactionManual || pt.Summary != "1. まとめ" ||
		pt.TokensBefore == nil || *pt.TokensBefore != 36524 || pt.TokensAfter == nil || *pt.TokensAfter != 8154 {
		t.Fatalf("%+v", pt)
	}

	// 要約の区切りが来ないまま終わったら失敗
	p = newParser("/w", true)
	_, done = feedAll(t, p, `{"type":"result","subtype":"success","is_error":false}`)
	if done == nil || done.Status != protocol.ChatStatusFailed {
		t.Fatalf("%+v", done)
	}

	// 自動の要約は本文が来なくても result の前に送る
	p = newParser("/w", false)
	events, _ = feedAll(t, p,
		`{"type":"system","subtype":"compact_boundary","compact_metadata":{"trigger":"auto","pre_tokens":5}}`,
		`{"type":"result","subtype":"success","is_error":false}`,
	)
	if len(events) != 1 || events[0].Part.Reason != protocol.CompactionThreshold {
		t.Fatalf("%+v", events)
	}
}

func TestBuildRunArgsAndPrompt(t *testing.T) {
	args := buildRunArgs(harness.RunRequest{Model: "opus", Effort: "high", SessionID: "s-1"})
	joined := strings.Join(args, " ")
	for _, want := range []string{"-p", "--output-format stream-json", "--include-partial-messages", "--permission-mode bypassPermissions", "--model opus", "--effort high", "--resume s-1"} {
		if !strings.Contains(joined, want) {
			t.Fatalf("%q に %q がありません", joined, want)
		}
	}
	if j := strings.Join(buildRunArgs(harness.RunRequest{}), " "); strings.Contains(j, "--model") || strings.Contains(j, "--resume") || strings.Contains(j, "--effort") {
		t.Fatal(j)
	}
	if s := promptText(harness.RunRequest{Compact: true, Instructions: " 短く "}); s != "/compact 短く" {
		t.Fatal(s)
	}
	if s := promptText(harness.RunRequest{Compact: true}); s != "/compact" {
		t.Fatal(s)
	}
	if s := promptText(harness.RunRequest{Text: "やること"}); s != "やること" {
		t.Fatal(s)
	}
}

func TestModels(t *testing.T) {
	if _, err := (&ClaudeCode{Command: "remoru-no-such-claude"}).Models(context.Background()); harness.AsError(err).Kind != harness.KindCLINotFound {
		t.Fatal(err)
	}
	// 偽の claude は入力の initialize を確かめてから、ほかの行に続けて応答を返す
	script := `read line
case "$line" in *'"subtype":"initialize"'*) ;; *) exit 3 ;; esac
case "$*" in *"--input-format stream-json"*) ;; *) exit 4 ;; esac
echo '{"type":"system","subtype":"other"}'
echo '{"type":"control_response","response":{"subtype":"success","request_id":"remoru-models","response":{"commands":[],"models":[` +
		`{"value":"default","displayName":"Default (recommended)","supportsEffort":true,"supportedEffortLevels":["low","high"]},` +
		`{"value":"opus","displayName":"Opus 5.5","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"]},` +
		`{"value":"fable","displayName":"Fable 5.2","supportsEffort":true,"supportedEffortLevels":["low","medium"]},` +
		`{"value":"claude-haiku-4-5","displayName":"Haiku 4.5","overflow":true},` +
		`{"value":"haiku","displayName":"Haiku 5.5","supportsEffort":false}]}}}'
`
	ms, err := fakeClaude(t, script).Models(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	type m struct{ id, name, efforts, def string }
	var got []m
	for _, x := range ms {
		d := ""
		if x.DefaultEffort != nil {
			d = *x.DefaultEffort
		}
		got = append(got, m{x.ID, x.Name, strings.Join(x.Efforts, ","), d})
	}
	want := []m{
		{"opus", "Claude Opus 5.5", "low,medium,high,xhigh,max", "high"},
		{"fable", "Claude Fable 5.2", "low,medium", "medium"},
		{"haiku", "Claude Haiku 5.5", "", ""},
	}
	if !slices.Equal(got, want) {
		t.Fatalf("%+v", got)
	}
	if ms[2].Efforts == nil {
		t.Fatal("efforts must be [] not null")
	}
	// 失敗の応答・応答なし・期限切れ
	failing := `read line; echo '{"type":"control_response","response":{"subtype":"error","request_id":"remoru-models","error":"not logged in"}}'`
	if _, err := fakeClaude(t, failing).Models(context.Background()); err == nil || !strings.Contains(err.Error(), "not logged in") {
		t.Fatal(err)
	}
	if _, err := fakeClaude(t, "exit 0").Models(context.Background()); err == nil {
		t.Fatal("応答が無いのに成功しました")
	}
	slow := fakeClaude(t, "exec sleep 30")
	slow.ModelsTimeout = 200 * time.Millisecond
	start := time.Now()
	if _, err := slow.Models(context.Background()); err == nil || time.Since(start) > 10*time.Second {
		t.Fatal(err, time.Since(start))
	}
}

func TestCommands(t *testing.T) {
	cfg, cwd := t.TempDir(), t.TempDir()
	write := func(path, body string) {
		t.Helper()
		if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte(body), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	write(filepath.Join(cfg, "commands", "review.md"), "---\ndescription: \"見直す\"\n---\n本文")
	write(filepath.Join(cfg, "commands", "git", "pr.md"), "# PR を作る\n")
	write(filepath.Join(cfg, "skills", "deploy", "SKILL.md"), "---\nname: deploy\ndescription: 出す\n---\n")
	write(filepath.Join(cwd, ".claude", "commands", "review.md"), "---\ndescription: プロジェクトの見直し\n---\n")
	write(filepath.Join(cfg, "skills", "empty", "README.md"), "")
	c := &ClaudeCode{ConfigDir: cfg}
	got, err := c.Commands(context.Background(), cwd)
	if err != nil {
		t.Fatal(err)
	}
	want := []protocol.AiCommand{
		{Name: "deploy", Description: "出す", Source: "skill"},
		{Name: "git:pr", Description: "PR を作る", Source: "command"},
		{Name: "review", Description: "プロジェクトの見直し", Source: "command"},
	}
	if !slices.Equal(got, want) {
		t.Fatalf("%+v", got)
	}
}

func TestResume(t *testing.T) {
	cfg, cwd := t.TempDir(), t.TempDir()
	c := &ClaudeCode{ConfigDir: cfg}
	if _, err := c.Resume(context.Background(), cwd); harness.AsError(err).Kind != harness.KindNotFound {
		t.Fatal(err)
	}
	dir := filepath.Join(cfg, "projects", projectDirName(cwd))
	if err := os.MkdirAll(dir, 0o755); err != nil {
		t.Fatal(err)
	}
	old, newer := filepath.Join(dir, "old.jsonl"), filepath.Join(dir, "new.jsonl")
	for _, p := range []string{old, newer} {
		if err := os.WriteFile(p, []byte("{}\n"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	past := time.Now().Add(-time.Hour)
	if err := os.Chtimes(old, past, past); err != nil {
		t.Fatal(err)
	}
	if id, err := c.Resume(context.Background(), cwd); err != nil || id != "new" {
		t.Fatal(id, err)
	}
	if got := projectDirName("/home/a.b/re_po"); got != "-home-a-b-re-po" {
		t.Fatal(got)
	}
}

// 偽の claude（シェルスクリプト）で、起動・入力・中断を確かめる。
func fakeClaude(t *testing.T, script string) *ClaudeCode {
	t.Helper()
	dir := t.TempDir()
	bin := filepath.Join(dir, "claude")
	if err := os.WriteFile(bin, []byte("#!/bin/sh\n"+script), 0o755); err != nil {
		t.Fatal(err)
	}
	return &ClaudeCode{Command: bin}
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

func TestStartReadsStdinAndStreams(t *testing.T) {
	c := fakeClaude(t, `input=$(cat)
printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-9"}'
printf '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"%s"}},"parent_tool_use_id":null}\n' "$input|$*"
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"usage":{"input_tokens":1,"output_tokens":2}}'
`)
	run, err := c.Start(harness.RunRequest{Cwd: t.TempDir(), Model: "opus", Text: "hi"})
	if err != nil {
		t.Fatal(err)
	}
	events, done := collect(t, run)
	if done.Status != protocol.ChatStatusCompleted || len(events) != 2 || events[0].SessionID != "s-9" {
		t.Fatalf("%+v %+v", events, done)
	}
	if txt := events[1].Part.Text; !strings.HasPrefix(txt, "hi|-p ") || !strings.Contains(txt, "--model opus") {
		t.Fatal(txt)
	}
}

func TestStartAbort(t *testing.T) {
	old := harness.AbortGrace
	harness.AbortGrace = 200 * time.Millisecond
	t.Cleanup(func() { harness.AbortGrace = old })
	c := fakeClaude(t, `cat >/dev/null
printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-9"}'
sleep 30
`)
	run, err := c.Start(harness.RunRequest{Cwd: t.TempDir(), Text: "hi"})
	if err != nil {
		t.Fatal(err)
	}
	ev := <-run.Events
	if ev.SessionID != "s-9" {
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

func TestStartEOFWithoutResult(t *testing.T) {
	c := fakeClaude(t, "cat >/dev/null\necho 'Not logged in' >&2\nexit 1\n")
	run, err := c.Start(harness.RunRequest{Cwd: t.TempDir(), Text: "hi"})
	if err != nil {
		t.Fatal(err)
	}
	_, done := collect(t, run)
	if done.Status != protocol.ChatStatusFailed || !strings.Contains(done.Error.Message, "Not logged in") {
		t.Fatalf("%+v", done)
	}
}

// loginSteps は Login を動かし、届いた進み具合を返す。answer は入力の求めに答える値（ID ごと）。
func loginSteps(t *testing.T, c *ClaudeCode, answers map[string]string) ([]protocol.AiLoginStep, error) {
	t.Helper()
	ch := make(chan protocol.AiLoginAnswer, 4)
	var steps []protocol.AiLoginStep
	errc := make(chan error, 1)
	stepc := make(chan protocol.AiLoginStep, 16)
	go func() {
		errc <- c.Login(context.Background(), providerID, harness.LoginIO{Step: func(s protocol.AiLoginStep) { stepc <- s }, Answers: ch})
	}()
	for {
		select {
		case s := <-stepc:
			steps = append(steps, s)
			if s.Kind == protocol.AiLoginStepPrompt {
				ch <- protocol.AiLoginAnswer{PromptID: s.PromptID, Value: answers[s.PromptID]}
			}
		case err := <-errc:
			return steps, err
		case <-time.After(30 * time.Second):
			t.Fatal("ログインが終わりません")
		}
	}
}

const fakeLogin = `[ "$1 $2 $3" = "auth login --console" ] || { echo "Error: bad args: $*"; exit 3; }
printf 'Opening browser to sign in\nIf the browser did not open, visit:\nhttps://claude.ai/oauth/authorize?x=1\nPaste code here if prompted > '
read code
[ "$code" = "good#s" ] && { echo "Login successful."; exit 0; }
echo "Couldn't log in: That code wasn't accepted."; exit 1
`

func TestLogin(t *testing.T) {
	c := fakeClaude(t, fakeLogin)
	steps, err := loginSteps(t, c, map[string]string{methodPromptID: methodConsole, harness.CLILoginPromptID: "good#s"})
	if err != nil {
		t.Fatal(err)
	}
	if len(steps) != 3 || steps[0].Input != protocol.AiLoginInputSelect || steps[1].URL != "https://claude.ai/oauth/authorize?x=1" ||
		steps[2].PromptID != harness.CLILoginPromptID {
		t.Fatalf("%+v", steps)
	}
}

func TestLoginRejectedCode(t *testing.T) {
	c := fakeClaude(t, fakeLogin)
	_, err := loginSteps(t, c, map[string]string{methodPromptID: methodConsole, harness.CLILoginPromptID: "bad"})
	he := harness.AsError(err)
	if he.Kind != harness.KindCommandFailed || he.Msg != "Couldn't log in: That code wasn't accepted." {
		t.Fatal(err)
	}
}

func TestLoginOtherProvider(t *testing.T) {
	if err := New().Login(context.Background(), "openai", harness.LoginIO{}); harness.AsError(err).Kind != harness.KindInvalidParam {
		t.Fatal(err)
	}
}

func TestLogout(t *testing.T) {
	c := fakeClaude(t, `[ "$1 $2" = "auth logout" ] && exit 0; exit 1`)
	if err := c.DeleteProvider(context.Background(), providerID); err != nil {
		t.Fatal(err)
	}
	if err := c.DeleteProvider(context.Background(), "x"); harness.AsError(err).Kind != harness.KindNotFound {
		t.Fatal(err)
	}
}

func TestLoginEnvHidesBrowser(t *testing.T) {
	env := loginEnv([]string{"HOME=/h", "DISPLAY=:0", "BROWSER=firefox", "WAYLAND_DISPLAY=w"})
	if !slices.Equal(env, []string{"HOME=/h", "BROWSER=false"}) {
		t.Fatal(env)
	}
}

// 別の content block・別の応答の本文は空行で区切る（1 つの段落にくっつけない）
func TestParseTextBlocksSeparated(t *testing.T) {
	p := newParser("/w", false)
	delta := func(idx int, text string) string {
		return `{"type":"stream_event","event":{"type":"content_block_delta","index":` + strconv.Itoa(idx) + `,"delta":{"type":"text_delta","text":"` + text + `"}},"session_id":"s-1","parent_tool_use_id":null}`
	}
	start := `{"type":"stream_event","event":{"type":"message_start"},"session_id":"s-1","parent_tool_use_id":null}`
	events, _ := feedAll(t, p, start, delta(0, "調べま"), delta(0, "す。"), delta(2, "見つけました。"), start, delta(0, "直しました。"))
	var text string
	for _, ev := range events {
		if ev.Part != nil && ev.Part.Kind == protocol.PartKindText {
			text += ev.Part.Text
		}
	}
	if want := "調べます。\n\n見つけました。\n\n直しました。"; text != want {
		t.Fatalf("got %q, want %q", text, want)
	}
}
