package main

import (
	"bytes"
	"strings"
	"testing"
)

func TestRun(t *testing.T) {
	cases := []struct {
		args   []string
		code   int
		stdout string
		stderr string
	}{
		{[]string{"--version"}, 0, "remoru 0.0.0-dev", ""},
		{[]string{"--help"}, 0, "使い方", ""},
		{nil, 2, "", "使い方"},
		{[]string{"host"}, 2, "", "使い方"},
		{[]string{"host", "dump", "--bogus"}, 2, "", "flag provided but not defined"},
		{[]string{"host", "verify", "extra"}, 2, "", "余分な引数"},
		{[]string{"host", "token", "--bogus"}, 2, "", "flag provided but not defined"},
		{[]string{"nope"}, 2, "", "知らないコマンド"},
	}
	for _, c := range cases {
		var out, errOut bytes.Buffer
		if got := run(c.args, &out, &errOut); got != c.code {
			t.Errorf("%v: code = %d, want %d", c.args, got, c.code)
		}
		if !strings.Contains(out.String(), c.stdout) || !strings.Contains(errOut.String(), c.stderr) {
			t.Errorf("%v: stdout=%q stderr=%q", c.args, out.String(), errOut.String())
		}
	}
}
