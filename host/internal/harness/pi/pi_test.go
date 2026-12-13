package pi

import (
	"context"
	"encoding/json/v2"
	"errors"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

func shortGrace(t *testing.T) {
	old := harness.AbortGrace
	harness.AbortGrace = 300 * time.Millisecond
	t.Cleanup(func() { harness.AbortGrace = old })
}

// fakePi は body を中身にした pi の代わりを置き、それを使う Pi を返す。
func fakePi(t *testing.T, body string) (*Pi, string) {
	t.Helper()
	dir := t.TempDir()
	path := filepath.Join(dir, "pi")
	if err := os.WriteFile(path, []byte("#!/bin/sh\n"+body), 0o755); err != nil {
		t.Fatal(err)
	}
	p := New()
	p.Command = path
	p.RPCTimeout = 3 * time.Second
	return p, dir
}

func collect(t *testing.T, run *harness.Run) ([]harness.Event, harness.Done) {
	t.Helper()
	var evs []harness.Event
	timeout := time.After(20 * time.Second)
	for {
		select {
		case ev, ok := <-run.Events:
			if !ok {
				select {
				case d := <-run.Done:
					return evs, d
				case <-timeout:
					t.Fatal("no done")
				}
			}
			evs = append(evs, ev)
		case <-timeout:
			t.Fatal("timed out")
		}
	}
}

func waitPid(t *testing.T, path string) int {
	t.Helper()
	for range 300 {
		if b, err := os.ReadFile(path); err == nil && strings.HasSuffix(string(b), "\n") {
			n, _ := strconv.Atoi(strings.TrimSpace(string(b)))
			return n
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatal("pid file")
	return 0
}

func dead(pid int) bool { return errors.Is(syscall.Kill(pid, 0), syscall.ESRCH) }

func TestStartStreamsFixtureWithOneDone(t *testing.T) {
	fx, _ := filepath.Abs("testdata/tool_and_edit.jsonl")
	p, dir := fakePi(t, `echo "$@" > "`+"$(dirname \"$0\")"+`/args"; pwd > "$(dirname "$0")/cwd"
read -r a; read -r b; printf '%s\n%s\n' "$a" "$b" > "$(dirname "$0")/stdin"
cat '`+fx+`'
read rest`)
	work := t.TempDir()
	run, err := p.Start(harness.RunRequest{Cwd: work, Model: "google/x", Effort: "low", Text: "こんにちは\n2 行目", SessionID: "s-1"})
	if err != nil {
		t.Fatal(err)
	}
	evs, done := collect(t, run)
	if done.Status != protocol.ChatStatusCompleted || len(evs) != 7 || evs[0].SessionID == "" {
		t.Fatalf("%+v %+v", done, evs)
	}
	args, _ := os.ReadFile(filepath.Join(dir, "args"))
	home, _ := os.UserHomeDir()
	wantArgs := "--agent-dir " + filepath.Join(home, ".pi", "agent") + " --mode rpc --model google/x --thinking low --session-id s-1"
	if strings.TrimSpace(string(args)) != wantArgs {
		t.Fatal(string(args))
	}
	cwd, _ := os.ReadFile(filepath.Join(dir, "cwd"))
	if real, _ := filepath.EvalSymlinks(work); strings.TrimSpace(string(cwd)) != real {
		t.Fatal(string(cwd))
	}
	in, _ := os.ReadFile(filepath.Join(dir, "stdin"))
	lines := strings.Split(strings.TrimSpace(string(in)), "\n")
	var prompt map[string]string
	if len(lines) != 2 || json.Unmarshal([]byte(lines[1]), &prompt) != nil || prompt["message"] != "こんにちは\n2 行目" || prompt["id"] != "remoru-prompt" {
		t.Fatal(string(in))
	}
}

func TestStartCompactSendsCompactCommand(t *testing.T) {
	p, dir := fakePi(t, `read -r a; read -r b; printf '%s\n%s\n' "$a" "$b" > "$(dirname "$0")/stdin"
echo '{"type":"compaction_end","reason":"manual","result":{"summary":"要約","tokensBefore":10,"estimatedTokensAfter":3},"aborted":false}'
echo '{"id":"remoru-compact","type":"response","command":"compact","success":true,"data":{"summary":"要約"}}'
read rest`)
	run, err := p.Start(harness.RunRequest{Cwd: t.TempDir(), Model: "google/x", SessionID: "s-1", Compact: true, Instructions: "コードの変更に絞る"})
	if err != nil {
		t.Fatal(err)
	}
	evs, done := collect(t, run)
	if done.Status != protocol.ChatStatusCompleted || len(evs) != 1 || evs[0].Part.Kind != protocol.PartKindCompaction || evs[0].Part.Summary != "要約" {
		t.Fatalf("%+v %+v", done, evs)
	}
	in, _ := os.ReadFile(filepath.Join(dir, "stdin"))
	lines := strings.Split(strings.TrimSpace(string(in)), "\n")
	var cmd map[string]string
	if len(lines) != 2 || json.Unmarshal([]byte(lines[1]), &cmd) != nil || cmd["type"] != "compact" || cmd["id"] != "remoru-compact" || cmd["customInstructions"] != "コードの変更に絞る" {
		t.Fatal(string(in))
	}
}

func TestMalformedStdoutFailsOnce(t *testing.T) {
	p, _ := fakePi(t, `echo 'not json'; sleep 30`)
	run, _ := p.Start(harness.RunRequest{Cwd: t.TempDir()})
	_, done := collect(t, run)
	if done.Status != protocol.ChatStatusFailed || done.Error.Code != protocol.ErrorCodeHarnessUnavailable || !strings.Contains(done.Error.Message, "JSON") {
		t.Fatalf("%+v", done.Error)
	}
}

func TestUnexpectedExitFailsWithStderr(t *testing.T) {
	p, _ := fakePi(t, `echo 'model not found' >&2; exit 3`)
	run, _ := p.Start(harness.RunRequest{Cwd: t.TempDir()})
	_, done := collect(t, run)
	if done.Status != protocol.ChatStatusFailed || !strings.Contains(done.Error.Message, "終了コード 3") || !strings.Contains(done.Error.Message, "model not found") {
		t.Fatalf("%+v", done.Error)
	}
}

func TestAbortKillsChildIgnoringSIGTERM(t *testing.T) {
	shortGrace(t)
	p, dir := fakePi(t, `trap '' TERM; echo $$ > "$(dirname "$0")/pid"; while :; do sleep 0.05; done`)
	run, _ := p.Start(harness.RunRequest{Cwd: t.TempDir()})
	pid := waitPid(t, filepath.Join(dir, "pid"))
	start := time.Now()
	run.Abort()
	run.Abort()
	_, done := collect(t, run)
	if done.Status != protocol.ChatStatusAborted || time.Since(start) < harness.AbortGrace || !dead(pid) {
		t.Fatalf("%+v %v", done, time.Since(start))
	}
}

func TestAbortWorksWithoutReadingEvents(t *testing.T) {
	shortGrace(t)
	p, _ := fakePi(t, `i=0; while [ $i -lt 2000 ]; do echo '{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"x"}}'; i=$((i+1)); done; sleep 30`)
	run, _ := p.Start(harness.RunRequest{Cwd: t.TempDir()})
	time.Sleep(300 * time.Millisecond) // 送り口がいっぱいになるまで待つ
	run.Abort()
	select {
	case d := <-run.Done:
		if d.Status != protocol.ChatStatusAborted {
			t.Fatal(d)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("abort blocked on a full event buffer")
	}
}

func TestLargePromptAndLargeStdoutDoNotDeadlock(t *testing.T) {
	// 標準入力を読む前に大量に書く Pi でも、書き込みと読み取りが並ぶので詰まらない
	p, _ := fakePi(t, `i=0; while [ $i -lt 3000 ]; do echo '{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"`+strings.Repeat("y", 500)+`"}}'; i=$((i+1)); done
read a; read b; echo '{"type":"agent_settled","aborted":false}'; read rest`)
	run, _ := p.Start(harness.RunRequest{Cwd: t.TempDir(), Text: strings.Repeat("あ", 1<<20)})
	evs, done := collect(t, run)
	if done.Status != protocol.ChatStatusCompleted || len(evs) != 3000 {
		t.Fatal(done, len(evs))
	}
}

func TestOversizedLineFailsAndStopsGroup(t *testing.T) {
	shortGrace(t)
	old := maxLineBytes
	maxLineBytes = 1024
	t.Cleanup(func() { maxLineBytes = old })
	p, dir := fakePi(t, `sleep 30 & echo $! > "$(dirname "$0")/pid"; head -c 5000 /dev/zero | tr '\0' a; echo; sleep 30`)
	run, _ := p.Start(harness.RunRequest{Cwd: t.TempDir()})
	_, done := collect(t, run)
	if done.Status != protocol.ChatStatusFailed || !strings.Contains(done.Error.Message, "上限") {
		t.Fatal(done.Error)
	}
	if !dead(waitPid(t, filepath.Join(dir, "pid"))) {
		t.Fatal("descendant survived")
	}
}

func TestStartStopsBackgroundDescendantOnNormalExit(t *testing.T) {
	shortGrace(t)
	p, dir := fakePi(t, `sleep 30 & echo $! > "$(dirname "$0")/pid"; read a; read b; echo '{"type":"agent_settled"}'; read rest`)
	run, _ := p.Start(harness.RunRequest{Cwd: t.TempDir()})
	_, done := collect(t, run)
	if done.Status != protocol.ChatStatusCompleted || !dead(waitPid(t, filepath.Join(dir, "pid"))) {
		t.Fatal(done)
	}
}

const modelsResponder = `echo "$@" > "$(dirname "$0")/args"
read req
echo '{"type":"response","id":"other","command":"get_available_models","success":true,"data":{"models":[]}}'
echo '{"type":"event"}'
cat "$(dirname "$0")/models.json"; echo
read rest`

func TestModelsFromCLI(t *testing.T) {
	p, dir := fakePi(t, modelsResponder)
	p.AgentDir = filepath.Join(dir, "host-pi")
	t.Setenv("PI_CODING_AGENT_DIR", filepath.Join(dir, "other-pi"))
	fx, _ := os.ReadFile("testdata/available_models.json")
	os.WriteFile(filepath.Join(dir, "models.json"), []byte(strings.TrimSpace(string(fx))), 0o644)
	models, err := p.Models(context.Background())
	if err != nil || len(models) != 5 {
		t.Fatal(models, err)
	}
	args, _ := os.ReadFile(filepath.Join(dir, "args"))
	want := "--agent-dir " + p.AgentDir + " --mode rpc --no-session"
	if strings.TrimSpace(string(args)) != want {
		t.Fatalf("args = %q, want %q", args, want)
	}
}

func TestCommandsFromCLI(t *testing.T) {
	p, dir := fakePi(t, `echo "$@" > "$(dirname "$0")/args"; pwd > "$(dirname "$0")/cwd"
read req
echo '{"type":"response","id":"remoru-commands","command":"get_commands","success":true,"data":{"commands":[{"name":"skill:foo","description":"foo のスキル","source":"skill"},{"name":"","source":"extension"},{"name":"fix","source":"prompt"}]}}'
read rest`)
	work := t.TempDir()
	cmds, err := p.Commands(context.Background(), work)
	if err != nil || len(cmds) != 2 || cmds[0].Name != "skill:foo" || cmds[0].Description != "foo のスキル" || cmds[1].Name != "fix" || cmds[1].Description != "" {
		t.Fatal(cmds, err)
	}
	args, _ := os.ReadFile(filepath.Join(dir, "args"))
	home, _ := os.UserHomeDir()
	want := "--agent-dir " + filepath.Join(home, ".pi", "agent") + " --mode rpc --no-session"
	if strings.TrimSpace(string(args)) != want {
		t.Fatal(string(args))
	}
	cwd, _ := os.ReadFile(filepath.Join(dir, "cwd"))
	if real, _ := filepath.EvalSymlinks(work); strings.TrimSpace(string(cwd)) != real {
		t.Fatal(string(cwd))
	}
}

func TestResumeFromCLI(t *testing.T) {
	p, dir := fakePi(t, `echo "$@" > "$(dirname "$0")/args"
read req
echo '{"type":"response","id":"remoru-state","command":"get_state","success":true,"data":{"sessionId":"latest-session"}}'
read rest`)
	sid, err := p.Resume(context.Background(), t.TempDir())
	if err != nil || sid != "latest-session" {
		t.Fatalf("sid = %q, err = %v", sid, err)
	}
	args, _ := os.ReadFile(filepath.Join(dir, "args"))
	if !strings.Contains(string(args), "--mode rpc --continue") {
		t.Fatalf("args = %s", args)
	}
}

func TestModelsTimeoutAndMissingCLI(t *testing.T) {
	shortGrace(t)
	p, _ := fakePi(t, `echo boom >&2; sleep 30`)
	p.RPCTimeout = 300 * time.Millisecond
	_, err := p.Models(context.Background())
	if err == nil || !strings.Contains(err.Error(), "タイムアウト") || !strings.Contains(err.Error(), "boom") {
		t.Fatal(err)
	}
	p, _ = fakePi(t, `exit 0`)
	p.Command = filepath.Join(t.TempDir(), "missing")
	for _, err := range []error{
		func() error { _, err := p.Models(context.Background()); return err }(),
		func() error { _, err := p.Start(harness.RunRequest{}); return err }(),
	} {
		if he := harness.AsError(err); he.Kind != harness.KindCLINotFound {
			t.Fatal(err)
		}
	}
}
