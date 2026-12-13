package cli

import (
	"bytes"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/itiwoja/remoru/host/internal/install"
)

func TestInstallFlags(t *testing.T) {
	for _, args := range [][]string{{"--port", "0"}, {"--port", "70000"}, {"--serve-port", "0"}, {"--serve-port", "70000"}, {"extra"}, {"--bogus"}} {
		var out, errb bytes.Buffer
		if code := Install(args, install.RealSystem{}, &out, &errb); code != 2 {
			t.Errorf("%v: code=%d %s", args, code, errb.String())
		}
	}
}

func TestInstallUserStepPrintsOneJSONLine(t *testing.T) {
	if os.Geteuid() == 0 {
		t.Skip("root では実行者側ステップを動かさない")
	}
	tmp := t.TempDir()
	data, repos := filepath.Join(tmp, "d"), filepath.Join(tmp, "r")
	var out, errb bytes.Buffer
	if code := InstallUserStep([]string{"--data-dir", data, "--repos-root", repos}, &out, &errb); code != 0 {
		t.Fatalf("code=%d %s", code, errb.String())
	}
	if strings.Count(out.String(), "\n") != 1 {
		t.Fatalf("%q", out.String())
	}
	var res install.UserStepResult
	if err := json.Unmarshal(out.Bytes(), &res); err != nil || res.Token == nil || !res.ConfigSaved {
		t.Fatal(res, err)
	}
	if _, err := os.Stat(filepath.Join(data, DBFileName)); err != nil {
		t.Fatal(err)
	}
	if code := InstallUserStep([]string{"--data-dir", data}, &out, &errb); code != 2 {
		t.Fatal("--repos-root なしで通った")
	}
}
