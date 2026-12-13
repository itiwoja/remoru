package install

import (
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
)

func TestDetectPlatform(t *testing.T) {
	wsl2 := "Linux version 5.15.153.1-microsoft-standard-WSL2"
	wsl1 := "Linux version 4.4.0-19041-Microsoft"
	cases := []struct {
		ver     string
		interop bool
		distro  string
		want    Platform
	}{
		{"Linux version 6.1.0", false, "", PlatformLinux},
		{"", false, "", PlatformLinux},
		{wsl2, true, "Ubuntu", PlatformWSL2},
		{"Linux version 6.1.0", true, "", PlatformWSL2},
		{"Linux version 6.1.0", false, "Ubuntu", PlatformWSL2},
		// WSL1 も WSL_DISTRO_NAME・WSLInterop を持つので、/proc/version を先に見る
		{wsl1, true, "Ubuntu", PlatformWSL1},
		{wsl1, false, "", PlatformWSL1},
	}
	for _, c := range cases {
		if got := detectPlatform(c.ver, c.interop, c.distro); got != c.want {
			t.Errorf("%+v: got %v", c, got)
		}
	}
}

func TestSystemdRunning(t *testing.T) {
	if !systemdRunning(PlatformLinux, "systemd\n", false) || !systemdRunning(PlatformLinux, "init", true) ||
		systemdRunning(PlatformLinux, "init\n", false) || systemdRunning(PlatformLinux, "", false) {
		t.Fatal("linux")
	}
	// WSL2 は PID 1 が systemd であることが必須
	if !systemdRunning(PlatformWSL2, "systemd\n", false) || systemdRunning(PlatformWSL2, "init\n", true) || systemdRunning(PlatformWSL2, "", true) {
		t.Fatal("wsl2")
	}
}

func TestCheckEnvironmentOrder(t *testing.T) {
	ok := envFacts{platform: PlatformLinux, systemdRunning: true, isRoot: true, sudoUser: "alice"}
	if checkEnvironment(ok) != nil {
		t.Fatal("ok")
	}
	f := ok
	f.platform, f.systemdRunning = PlatformWSL1, false
	if !strings.Contains(checkEnvironment(f).Error(), "wsl --set-version <ディストロ> 2") {
		t.Fatal("WSL1 が systemd より先")
	}
}

func TestUnderMntAndIsWithin(t *testing.T) {
	for _, p := range []string{"/mnt/c/x", "/mnt/wsl", "/mnt/c/../c/x", "/mnt"} {
		if !underMnt(p) {
			t.Errorf("%s", p)
		}
	}
	for _, p := range []string{"/home/a/x", "/mntx/a"} {
		if underMnt(p) {
			t.Errorf("%s", p)
		}
	}
	if isWithin("/srv/xy", "/srv/x") || !isWithin("/srv/x", "/srv/x") || !isWithin("/srv/x/y", "/srv/x") {
		t.Fatal("isWithin")
	}
}

func TestParsePasswdEntry(t *testing.T) {
	passwd := "root:x:0:0:root:/root:/bin/bash\nalice:x:1000:1001:Alice,,,:/home/alice:/usr/bin/zsh\n"
	u, ok := parsePasswdEntry(passwd, "alice")
	if !ok || u != (User{Name: "alice", UID: 1000, GID: 1001, Home: "/home/alice"}) {
		t.Fatal(u, ok)
	}
	for _, c := range []string{"", "alice:x:abc:1:::\n", "alice:x:1:1:x::/bin/sh\n", "# c\nalice:x\n"} {
		if _, ok := parsePasswdEntry(c, "alice"); ok {
			t.Errorf("%q", c)
		}
	}
	if _, ok := parsePasswdEntry(passwd, "bob"); ok {
		t.Fatal("bob")
	}
}

func TestLoginPathFromOutput(t *testing.T) {
	if p, _ := loginPathFromOutput("noise\n/a:/b\n\n"); p != "/a:/b" {
		t.Fatal(p)
	}
	if _, ok := loginPathFromOutput("\n \n"); ok {
		t.Fatal("空")
	}
}

func TestResolvePaths(t *testing.T) {
	p, err := resolvePaths("/home/alice", "", "")
	if err != nil || p != (paths{"/home/alice/.local/share/remoru", "/home/alice/remoru/repos"}) {
		t.Fatal(p, err)
	}
	p, err = resolvePaths("/home/alice", "/srv/r/", "/srv/repos")
	if err != nil || p != (paths{"/srv/r", "/srv/repos"}) {
		t.Fatal(p, err)
	}
	bad := [][3]string{
		{"home", "", ""}, {"/h", "rel", ""}, {"/h", "", "rel"},
		{"/h", "/srv/x", "/srv/x"}, {"/h", "/srv/x", "/srv/x/repos"}, {"/h", "/srv/x/data", "/srv/x"}, {"/h", "/srv/x/", "/srv/x"},
		{"/h", "/srv/../etc", "/srv/y"}, {"/h", "/srv/a", "/srv/b/../c"},
		{"/home/alice", "/home/alice/remoru/repos/d", ""},
	}
	for _, b := range bad {
		if _, err := resolvePaths(b[0], b[1], b[2]); err == nil {
			t.Errorf("%v accepted", b)
		}
	}
	if _, err := resolvePaths("/h", "/srv/x", "/srv/xy"); err != nil {
		t.Fatal("名前の前方一致は別")
	}
}

func TestToolNotices(t *testing.T) {
	all := func(p string) bool { return strings.HasPrefix(p, "/x/bin/") }
	if n := toolNotices("/y:/x/bin", all); len(n) != 0 {
		t.Fatal(n)
	}
	n := toolNotices("/y", func(string) bool { return false })
	if len(n) != 3 || !strings.Contains(n[0], "重要") || strings.Contains(n[1], "重要") || strings.Contains(n[2], "重要") {
		t.Fatal(n)
	}
	for _, s := range n[:2] {
		if !strings.Contains(s, "npm install") {
			t.Fatal(s)
		}
	}
	// 案内するのは pi・claude・agy だけ（opencode が無くても何も出さない）
	if n := toolNotices("/y:", func(p string) bool { return p == "/y/pi" || p == "/y/claude" || p == "/y/agy" }); len(n) != 0 {
		t.Fatal(n)
	}
}

func TestParseTailscaleStatus(t *testing.T) {
	if s, o := parseTailscaleStatus(CmdOutput{Success: true, Stdout: tsRunning}, nil); s != tailscaleLoggedIn || o != "https://box.tail1234.ts.net" {
		t.Fatal(s, o)
	}
	for _, out := range []string{
		`{"BackendState":"NeedsLogin","Self":{"DNSName":"a.ts.net."}}`,
		`{"BackendState":"Running","Self":{"DNSName":""}}`,
		"garbage",
	} {
		if s, _ := parseTailscaleStatus(CmdOutput{Success: true, Stdout: out}, nil); s != tailscaleNotLoggedIn {
			t.Errorf("%s: %v", out, s)
		}
	}
	if s, _ := parseTailscaleStatus(CmdOutput{Stderr: "x"}, nil); s != tailscaleNotLoggedIn {
		t.Fatal(s)
	}
	if s, _ := parseTailscaleStatus(CmdOutput{}, os.ErrNotExist); s != tailscaleNotInstalled {
		t.Fatal(s)
	}
}

func TestSchtasks(t *testing.T) {
	want := []string{"/Create", "/TN", "Remoru Host (WSL)", "/SC", "ONLOGON", "/TR", "conhost.exe --headless wsl.exe -d Ubuntu --exec /bin/sleep infinity", "/F"}
	if got := schtasksArgs("Ubuntu"); !slices.Equal(got, want) {
		t.Fatal(got)
	}
	if got := schtasksArgs("Ubuntu 22.04"); !strings.Contains(got[6], `-d "Ubuntu 22.04" --exec`) {
		t.Fatal(got)
	}
	if got := schtasksManualCommand("Ubuntu"); got != `schtasks.exe /Create /TN "Remoru Host (WSL)" /SC ONLOGON /TR "conhost.exe --headless wsl.exe -d Ubuntu --exec /bin/sleep infinity" /F` {
		t.Fatal(got)
	}
	if got := schtasksManualCommand("Ubuntu 22.04"); !strings.Contains(got, `-d \"Ubuntu 22.04\" --exec`) {
		t.Fatal(got)
	}
}

func TestUnitText(t *testing.T) {
	u, err := unitText("alice", "/usr/bin/remoru", "/home/alice/.local/bin:/usr/bin", 1234, "/home/alice/data")
	if err != nil {
		t.Fatal(err)
	}
	for _, want := range []string{"User=alice\n", "Environment=\"PATH=/home/alice/.local/bin:/usr/bin\"\n", "Environment=\"REMORU_PORT=1234\"\n",
		"Environment=\"REMORU_DATA_DIR=/home/alice/data\"\n", "ExecStart=\"/usr/bin/remoru\" host serve\n", "Restart=on-failure\n", "[Install]\nWantedBy=multi-user.target\n"} {
		if !strings.Contains(u, want) {
			t.Errorf("%q がない", want)
		}
	}
	u, _ = unitText("alice", "/usr/bin/remoru", "/usr/bin", 0, "")
	if strings.Contains(u, "REMORU_PORT") || strings.Contains(u, "REMORU_DATA_DIR") {
		t.Fatal(u)
	}
	// systemd の引用規則：" と \ はエスケープ、% は %%、ExecStart の $ は $$
	u, _ = unitText("alice", "/opt/we ird/r$moru", "/a\"b:/c%d", 0, "")
	if !strings.Contains(u, "Environment=\"PATH=/a\\\"b:/c%%d\"\n") || !strings.Contains(u, "ExecStart=\"/opt/we ird/r$$moru\" host serve\n") {
		t.Fatal(u)
	}
	for _, v := range [][4]string{
		{"al\nice", "/x", "/p", ""}, {"alice", "/x\ny", "/p", ""}, {"alice", "/x", "/p\nUser=root\n#", ""},
		{"alice", "/x", "/p", "/d\r"}, {"alice", "/x", "/p\x07", ""},
	} {
		if _, err := unitText(v[0], v[1], v[2], 0, v[3]); err == nil {
			t.Errorf("%q accepted", v)
		}
	}
}

func TestUserCommandCandidates(t *testing.T) {
	u := User{Name: "alice", UID: 1000, GID: 1001, Home: "/home/alice"}
	c := userCommandCandidates(u, "/usr/bin/remoru", []string{"host", "install-user-step"})
	tail := []string{"env", "-i", "HOME=/home/alice", "USER=alice", "LOGNAME=alice", "PATH=/usr/local/bin:/usr/bin:/bin", "/usr/bin/remoru", "host", "install-user-step"}
	if len(c) != 3 ||
		!slices.Equal(c[0], append([]string{"runuser", "-u", "alice", "--"}, tail...)) ||
		!slices.Equal(c[1], append([]string{"setpriv", "--reuid=1000", "--regid=1001", "--init-groups"}, tail...)) ||
		!slices.Equal(c[2], append([]string{"sudo", "-u", "alice", "-H", "--"}, tail...)) {
		t.Fatal(c)
	}
}

func TestRealSystemWriteFileAndRun(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "remoru.service")
	var s RealSystem
	if err := s.WriteFile(path, "one\n", 0o644); err != nil {
		t.Fatal(err)
	}
	if err := s.WriteFile(path, "two\n", 0o644); err != nil {
		t.Fatal(err)
	}
	b, _ := os.ReadFile(path)
	fi, _ := os.Stat(path)
	ents, _ := os.ReadDir(dir)
	if string(b) != "two\n" || fi.Mode().Perm() != 0o644 || len(ents) != 1 {
		t.Fatal(string(b), fi.Mode(), ents)
	}
	if _, err := s.Run("remoru-no-such-command"); err == nil {
		t.Fatal("無いコマンドが err にならない")
	}
	out, err := s.Run("sh", "-c", "echo hi; exit 3")
	if err != nil || out.Success || strings.TrimSpace(out.Stdout) != "hi" {
		t.Fatal(out, err)
	}
}
