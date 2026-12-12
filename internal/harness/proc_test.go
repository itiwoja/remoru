package harness

import (
	"bufio"
	"errors"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"
)

func shortGrace(t *testing.T) {
	old := AbortGrace
	AbortGrace = 300 * time.Millisecond
	t.Cleanup(func() { AbortGrace = old })
}

func waitPidFile(t *testing.T, path string) int {
	t.Helper()
	for range 200 {
		if b, err := os.ReadFile(path); err == nil && strings.HasSuffix(string(b), "\n") {
			n, _ := strconv.Atoi(strings.TrimSpace(string(b)))
			return n
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatal("pid file not written")
	return 0
}

func TestTerminateEscalatesToSIGKILL(t *testing.T) {
	shortGrace(t)
	p, err := Start(exec.Command("sh", "-c", `trap '' TERM; while :; do sleep 0.05; done`), Pipes{})
	if err != nil {
		t.Fatal(err)
	}
	time.Sleep(100 * time.Millisecond)
	start := time.Now()
	p.Terminate(AbortGrace)
	if el := time.Since(start); el < AbortGrace {
		t.Fatalf("killed too early: %v", el)
	}
	if GroupAlive(p.Pgid()) {
		t.Fatal("group still alive")
	}
	if ws := p.State().Sys().(syscall.WaitStatus); !ws.Signaled() || ws.Signal() != syscall.SIGKILL {
		t.Fatal(p.StatusText())
	}
}

func TestShutdownStopsDescendantsAfterLeaderExits(t *testing.T) {
	shortGrace(t)
	pidFile := filepath.Join(t.TempDir(), "pid")
	p, err := Start(exec.Command("sh", "-c", `sleep 30 & echo $! > `+pidFile+`; exit 0`), Pipes{})
	if err != nil {
		t.Fatal(err)
	}
	child := waitPidFile(t, pidFile)
	if !p.Shutdown(2 * time.Second) {
		t.Fatal("leader should exit by itself")
	}
	if err := syscall.Kill(child, 0); !errors.Is(err, syscall.ESRCH) {
		t.Fatal("background child survived")
	}
}

func TestStartMissingBinary(t *testing.T) {
	_, err := ResolveBinary("remoru-no-such-cli")
	var he *Error
	if !errors.As(err, &he) || he.Kind != KindCLINotFound || he.Code() != "HARNESS_UNAVAILABLE" {
		t.Fatal(err)
	}
}

func TestParseProcStat(t *testing.T) {
	st, pg, ok := parseProcStat("123 (a b) c)) S 1 456 456 0")
	if !ok || st != 'S' || pg != 456 {
		t.Fatal(st, pg, ok)
	}
	if _, _, ok := parseProcStat("garbage"); ok {
		t.Fatal()
	}
}

func TestGroupAliveInProcIgnoresZombies(t *testing.T) {
	dir := t.TempDir()
	write := func(pid, stat string) {
		os.MkdirAll(filepath.Join(dir, pid), 0o755)
		os.WriteFile(filepath.Join(dir, pid, "stat"), []byte(stat), 0o644)
	}
	write("10", "10 (sh) Z 1 77 77")
	write("11", "11 (sh) S 1 78 78")
	if alive, ok := groupAliveInProc(77, dir); !ok || alive {
		t.Fatal("zombie only group should be dead")
	}
	if alive, _ := groupAliveInProc(78, dir); !alive {
		t.Fatal("running member")
	}
}

func TestReadLine(t *testing.T) {
	r := bufio.NewReaderSize(strings.NewReader("ab\r\n\ncd ef\nxyz"), 16)
	for _, want := range []string{"ab", "", "cd ef", "xyz"} {
		got, err := ReadLine(r, 100, "RPC")
		if err != nil || got != want {
			t.Fatalf("got %q %v want %q", got, err, want)
		}
	}
	if _, err := ReadLine(r, 100, "RPC"); err != io.EOF {
		t.Fatal(err)
	}
	// 上限ちょうど（CR は数えない）と超え。超えた行は読み捨てて次の行へ進む
	long := strings.Repeat("a", 40)
	r = bufio.NewReaderSize(strings.NewReader(long+"\r\n"+long+"b\nnext\n"), 16)
	if got, err := ReadLine(r, 40, "RPC"); err != nil || got != long {
		t.Fatal(err)
	}
	_, err := ReadLine(r, 40, "RPC")
	var he *Error
	if !errors.As(err, &he) || he.Kind != KindProtocol || !strings.Contains(he.Error(), "上限") {
		t.Fatal(err)
	}
	if got, _ := ReadLine(r, 40, "RPC"); got != "next" {
		t.Fatal(got)
	}
	if _, err := ReadLine(bufio.NewReader(strings.NewReader("\xff\n")), 40, "RPC"); err == nil {
		t.Fatal("invalid UTF-8 should fail")
	}
}

func TestSmallHelpers(t *testing.T) {
	patch := "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,4 @@\n line1\n---old-dashes\n+++new-pluses\n+added\n line3\n"
	if a, r := CountUnifiedDiffLines(patch); a != 2 || r != 1 {
		t.Fatal(a, r)
	}
	if TruncateChars("あいうえお", 3) != "あいう…" || TruncateChars("abc", 3) != "abc" {
		t.Fatal()
	}
	tb := NewTailBuffer(4)
	tb.Write([]byte("hello"))
	tb.Write([]byte("XY"))
	if tb.String() != "loXY" {
		t.Fatal(tb.String())
	}
	if StripANSI("\x1b[1;31mred\x1b[0m \x1b]0;title\x07ok \x1b]8;;u\x1b\\x") != "red ok x" {
		t.Fatal(StripANSI("\x1b[1;31mred\x1b[0m \x1b]0;title\x07ok \x1b]8;;u\x1b\\x"))
	}
}
