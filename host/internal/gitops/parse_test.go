package gitops

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"testing"

	"github.com/itiwoja/remoru/internal/protocol"
)

func jsonUnmarshal(b jsontext.Value, v any) error { return json.Unmarshal(b, v) }

func fmtSscan(s string, v *int) (int, error) { return fmt.Sscan(s, v) }

func TestValidateRepoURL(t *testing.T) {
	ok := []string{"https://github.com/a/b.git", "ssh://git@github.com/a/b", "git@github.com:a/b.git", "HTTPS://x/y"}
	ng := []string{"", "-u", "file:///x", "/abs/path", "relative", "ext::sh", "http://x/y", "git://x/y", "https://-x/y",
		"https://", "a b", "user@:path", "@host:path", "user@host:", "dir/user@host:path", "u@-h:p", "u@h@h:p"}
	for _, u := range ok {
		if !validateRepoURL(u, false) {
			t.Errorf("%q should be accepted", u)
		}
	}
	for _, u := range ng {
		if validateRepoURL(u, false) {
			t.Errorf("%q should be refused", u)
		}
	}
	if !validateRepoURL("/abs/path", true) {
		t.Error("local path allowed in tests")
	}
}

func TestValidateBranchName(t *testing.T) {
	for _, b := range []string{"main", "feature/x", "a-b_c.d", "日本語"} {
		if !validateBranchName(b) {
			t.Errorf("%q should be valid", b)
		}
	}
	for _, b := range []string{"", "@", "HEAD", "-x", "/x", "x/", "x.", "a//b", "a..b", "a@{b", "a b", "a~b", "a^b", "a:b", "a?b", "a*b", "a[b", "a\\b", "a\x7fb", "a\tb", ".x", "a/.b", "x.lock", "a/b.lock"} {
		if validateBranchName(b) {
			t.Errorf("%q should be invalid", b)
		}
	}
}

func TestExtractRepoName(t *testing.T) {
	cases := map[string]string{
		"https://github.com/a/b.git": "b", "git@github.com:a/repo.git": "repo", "https://x/y/": "y", "/tmp/origin.git": "origin", "plain": "plain",
	}
	for in, want := range cases {
		if got, ok := extractRepoName(in); !ok || got != want {
			t.Errorf("%q = %q", in, got)
		}
	}
	for _, in := range []string{"", "https://x/.git", "https://x/..", "/"} {
		if got, ok := extractRepoName(in); ok {
			t.Errorf("%q = %q, want none", in, got)
		}
	}
}

func TestParseCloneProgressLine(t *testing.T) {
	cases := []struct {
		line  string
		phase protocol.ClonePhase
		bytes int64 // -1 = nil
	}{
		{"Cloning into 'x'...", protocol.ClonePhaseConnecting, -1},
		{"remote: Enumerating objects: 10, done.", protocol.ClonePhaseReceiving, -1},
		{"Receiving objects:  50% (10/20), 1.50 MiB | 500.00 KiB/s", protocol.ClonePhaseReceiving, 1572864},
		{"Receiving objects: 100% (3/3), 220 bytes | 220.00 KiB/s, done.", protocol.ClonePhaseReceiving, 220},
		{"Receiving objects: 100% (3/3), done.", protocol.ClonePhaseReceiving, -1},
		{"Updating files: 100% (5/5), done.", protocol.ClonePhaseCheckout, -1},
		{"オブジェクトを受信中: 100% (3/3), 2.00 KiB | 1 KiB/s", protocol.ClonePhaseReceiving, 2048},
	}
	for _, c := range cases {
		ph, b, ok := parseCloneProgressLine(c.line)
		if !ok || ph != c.phase || (c.bytes < 0) != (b == nil) || (b != nil && int64(*b) != c.bytes) {
			t.Errorf("%q = %v %v %v", c.line, ph, b, ok)
		}
	}
	if _, _, ok := parseCloneProgressLine("warning: something"); ok {
		t.Error("unrelated line")
	}
}

func TestCloneFailureReason(t *testing.T) {
	if r := cloneFailureReason([]string{"Cloning", "fatal: no", "hint", "error: x"}, 128, false); r != "fatal: no\nerror: x" {
		t.Fatal(r)
	}
	if r := cloneFailureReason([]string{"a", "b"}, 1, false); r != "a\nb" {
		t.Fatal(r)
	}
	if r := cloneFailureReason(nil, 2, false); r != "git clone が終了コード 2 で失敗しました" {
		t.Fatal(r)
	}
	if r := cloneFailureReason(nil, -1, true); r != "git clone がシグナルにより中断されました" {
		t.Fatal(r)
	}
	var lines []string
	for i := range 100 {
		lines = pushLine(lines, fmt.Sprint(i))
	}
	if len(lines) != maxStderrLines || lines[0] != "36" {
		t.Fatal(len(lines), lines[0])
	}
}

func TestCappedBuffer(t *testing.T) {
	c := &cappedBuffer{max: 4}
	n, _ := c.Write([]byte("abcdef"))
	c.Write([]byte("gh"))
	if n != 6 || c.buf.String() != "abcd" {
		t.Fatal(c.buf.String())
	}
}
