package install

import (
	"errors"
	"strings"
	"testing"
)

func opts() Options { return Options{DefaultPort: 4649} }

func mustRun(t *testing.T, f *fakeSystem, o Options) string {
	t.Helper()
	lines, err := Run(f, o)
	if err != nil {
		t.Fatalf("install が失敗: %v", err)
	}
	return strings.Join(lines, "\n")
}

func mustFail(t *testing.T, f *fakeSystem, o Options) error {
	t.Helper()
	_, err := Run(f, o)
	if err == nil {
		t.Fatal("中断するはず")
	}
	return err
}

func isEnvErr(err error) bool {
	var e *EnvError
	return errors.As(err, &e)
}

func assertContains(t *testing.T, s string, subs ...string) {
	t.Helper()
	for _, sub := range subs {
		if !strings.Contains(s, sub) {
			t.Errorf("%q がない:\n%s", sub, s)
		}
	}
}

// ---- 環境チェック：各分岐で中断し、何も変えない ----

func TestAbortsOnEnvironmentProblems(t *testing.T) {
	cases := []struct {
		name  string
		setup func(*fakeSystem)
		want  error
		msg   string
	}{
		{"systemd なし", func(f *fakeSystem) {
			delete(f.existing, "/run/systemd/system")
			f.files["/proc/1/comm"] = "init\n"
		}, errNoSystemd, "systemd"},
		{"WSL1", func(f *fakeSystem) {
			f.files["/proc/version"] = "Linux version 4.4.0-19041-Microsoft"
			f.env["WSL_DISTRO_NAME"] = "Ubuntu"
		}, nil, "wsl --set-version Ubuntu 2"},
		{"root でない", func(f *fakeSystem) { f.root = false }, errNotRoot, "sudo"},
		{"SUDO_USER なし", func(f *fakeSystem) { delete(f.env, "SUDO_USER") }, errNoSudoUser, "sudo"},
		{"SUDO_USER が root", func(f *fakeSystem) { f.env["SUDO_USER"] = "root" }, errNoSudoUser, "sudo"},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			f := newLinux()
			c.setup(f)
			err := mustFail(t, f, opts())
			if !isEnvErr(err) || (c.want != nil && err != c.want) {
				t.Fatalf("err = %v", err)
			}
			assertContains(t, err.Error(), c.msg)
			if !f.nothingChanged() {
				t.Fatal("何かを変えた")
			}
		})
	}
}

func TestWSL2WithoutSystemdAborts(t *testing.T) {
	f := newWSL2()
	// /run/systemd/system は残っているが PID 1 は init
	f.files["/proc/1/comm"] = "init\n"
	err := mustFail(t, f, opts())
	if err != errWSL2NoSystemd {
		t.Fatal(err)
	}
	assertContains(t, err.Error(), "systemd=true")
	if !f.nothingChanged() {
		t.Fatal("何かを変えた")
	}
}

func TestAbortsOnMntPaths(t *testing.T) {
	for _, o := range []Options{
		{DataDir: "/mnt/c/remoru"},
		{ReposRoot: "/mnt/d/repos"},
	} {
		f := newLinux()
		o.DefaultPort = 4649
		err := mustFail(t, f, o)
		if !isEnvErr(err) || !strings.Contains(err.Error(), "/mnt") {
			t.Fatal(err)
		}
		if !f.nothingChanged() {
			t.Fatal("何かを変えた")
		}
	}
	// 実行者のホームが /mnt 上
	f := newLinux()
	f.files["/etc/passwd"] = "alice:x:1000:1000::/mnt/c/Users/alice:/bin/bash\n"
	if err := mustFail(t, f, opts()); !isEnvErr(err) {
		t.Fatal(err)
	}
	if !f.nothingChanged() {
		t.Fatal("何かを変えた")
	}
}

func TestAbortsOnUnknownUserBadPathsAndControlChars(t *testing.T) {
	f := newLinux()
	f.env["SUDO_USER"] = "bob"
	assertContains(t, mustFail(t, f, opts()).Error(), "bob")

	bad := []func(*Options, *fakeSystem){
		func(o *Options, _ *fakeSystem) { o.DataDir = "relative/dir" },
		func(o *Options, _ *fakeSystem) { o.DataDir = "/srv/../etc" },
		func(o *Options, _ *fakeSystem) { o.DataDir = "/home/alice/data\nUser=root\n#" },
		func(o *Options, _ *fakeSystem) { o.ReposRoot = "/home/alice/r\rx" },
		func(o *Options, _ *fakeSystem) { o.DataDir = "/home/alice/d\xff" },
		func(o *Options, _ *fakeSystem) { o.ReposRoot = "/home/alice/d\xff" },
		func(_ *Options, f *fakeSystem) { f.exe = "/opt/re\nmoru" },
		func(_ *Options, f *fakeSystem) { f.exe = "/opt/r\xffx" },
		func(o *Options, _ *fakeSystem) { o.DataDir, o.ReposRoot = "/home/alice/x", "/home/alice/x" },
		func(o *Options, _ *fakeSystem) { o.DataDir, o.ReposRoot = "/home/alice/x", "/home/alice/x/repos" },
		func(o *Options, _ *fakeSystem) { o.DataDir, o.ReposRoot = "/home/alice/x/data", "/home/alice/x" },
		func(o *Options, _ *fakeSystem) { o.Port = 70000 },
	}
	for i, b := range bad {
		f := newLinux()
		o := opts()
		b(&o, f)
		mustFail(t, f, o)
		if !f.nothingChanged() {
			t.Fatalf("case %d: 何かを変えた", i)
		}
		if _, ok := f.unit(); ok {
			t.Fatalf("case %d: unit を書いた", i)
		}
	}
}

// ---- 素の Linux の通常の流れ ----

func TestLinuxInstall(t *testing.T) {
	f := newLinux()
	out := mustRun(t, f, opts())
	if len(f.userSteps) != 1 || f.userSteps[0] != [2]string{"/home/alice/.local/share/remoru", "/home/alice/remoru/repos"} {
		t.Fatalf("user steps = %v", f.userSteps)
	}
	if f.configs["/home/alice/.local/share/remoru"] != "/home/alice/remoru/repos" {
		t.Fatalf("configs = %v", f.configs)
	}
	// root が書くのは unit だけ
	if len(f.writes) != 1 || f.writes[0].path != UnitPath || f.writes[0].mode != 0o644 {
		t.Fatalf("writes = %+v", f.writes)
	}
	unit := f.writes[0].contents
	assertContains(t, unit, "User=alice\n", "ExecStart=\"/usr/local/bin/remoru\" host serve\n", "Restart=on-failure\n", "WantedBy=multi-user.target\n",
		"Environment=\"PATH=/home/alice/.local/bin:/usr/bin\"\n")
	if strings.Contains(unit, "REMORU_PORT") || strings.Contains(unit, "REMORU_DATA_DIR") {
		t.Fatal(unit)
	}
	if !f.ran("as-user alice host install-user-step --data-dir /home/alice/.local/share/remoru --repos-root /home/alice/remoru/repos") {
		t.Fatal(f.commands)
	}
	if !(f.position("as-user alice") < f.position("systemctl daemon-reload") &&
		f.position("systemctl daemon-reload") < f.position("systemctl enable --now remoru.service")) {
		t.Fatalf("順番: %v", f.commands)
	}
	if !f.ran("tailscale serve --bg 4649") || f.ran("schtasks.exe") || f.ran("systemctl restart") {
		t.Fatal(f.commands)
	}
	assertContains(t, out, "トークン: TOKEN1", "https://box.tail1234.ts.net/#t=TOKEN1")
	if strings.Contains(out, "スリープ") || strings.Contains(out, "警告") {
		t.Fatal(out)
	}
}

func TestLoginPath(t *testing.T) {
	f := newLinux()
	f.setRule(rule{prefix: "sudo -u alice -i printenv PATH", ok: true, output: "motd noise\n/home/alice/.nvm/bin:/usr/bin\n"})
	mustRun(t, f, opts())
	u, _ := f.unit()
	assertContains(t, u, `Environment="PATH=/home/alice/.nvm/bin:/usr/bin"`)

	// 取れなければ今の PATH を使い、そう表示する
	f = newLinux()
	f.setRule(rule{prefix: "sudo -u alice -i printenv PATH", output: "no"})
	out := mustRun(t, f, opts())
	u, _ = f.unit()
	assertContains(t, u, `Environment="PATH=/usr/sbin:/usr/bin"`)
	assertContains(t, out, "警告", "今の PATH")

	// 制御文字のあるログイン PATH は使わない。今の PATH も使えなければ既定
	f = newLinux()
	f.setRule(rule{prefix: "sudo -u alice -i printenv PATH", ok: true, output: "/a:/b\x07\n"})
	f.env["PATH"] = "/usr/bin\nUser=root\n#"
	out = mustRun(t, f, opts())
	u, _ = f.unit()
	if strings.Contains(u, "User=root") {
		t.Fatal(u)
	}
	assertContains(t, u, `Environment="PATH=`+defaultPath+`"`)
	assertContains(t, out, "警告")
}

func TestPortAndDataDirGoToUnit(t *testing.T) {
	f := newLinux()
	o := opts()
	o.Port, o.DataDir, o.ReposRoot = 5000, "/home/alice/rdata", "/home/alice/code"
	out := mustRun(t, f, o)
	u, _ := f.unit()
	assertContains(t, u, `Environment="REMORU_PORT=5000"`, `Environment="REMORU_DATA_DIR=/home/alice/rdata"`)
	if f.userSteps[0] != [2]string{"/home/alice/rdata", "/home/alice/code"} || f.configs["/home/alice/rdata"] != "/home/alice/code" {
		t.Fatal(f.userSteps, f.configs)
	}
	if !f.ran("tailscale serve --bg 5000") {
		t.Fatal(f.commands)
	}
	assertContains(t, out, "REMORU_DATA_DIR=/home/alice/rdata", "REMORU_PORT=5000")
}

func TestMissingToolsAreReportedButInstallContinues(t *testing.T) {
	f := newLinux()
	delete(f.existing, "/home/alice/.local/bin/pi")
	delete(f.existing, "/home/alice/.local/bin/claude")
	out := mustRun(t, f, opts())
	assertContains(t, out, "【重要】pi", "claude が見つかりません")
	if strings.Contains(out, "opencode が見つかりません") || !f.ran("systemctl enable --now") {
		t.Fatal(out)
	}
}

// ---- tailscale ----

func TestTailscaleVariants(t *testing.T) {
	cases := []struct {
		name  string
		setup func(*fakeSystem, *Options)
		want  []string
	}{
		{"--no-serve", func(_ *fakeSystem, o *Options) { o.NoServe = true }, []string{"--no-serve", "sudo tailscale serve --bg 4649"}},
		{"tailscale なし", func(f *fakeSystem, _ *Options) { f.setRule(rule{prefix: "tailscale", missing: true}) }, []string{"tailscale が見つかりません"}},
		{"未ログイン", func(f *fakeSystem, _ *Options) {
			f.setRule(rule{prefix: "tailscale status", ok: true, output: tsLoggedOut})
		}, []string{"tailscale up"}},
		{"serve に失敗", func(f *fakeSystem, _ *Options) {
			f.setRule(rule{prefix: "tailscale serve --bg", output: "HTTPS not enabled"})
		}, []string{"警告", "HTTPS not enabled", "MagicDNS"}},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			f := newLinux()
			o := opts()
			c.setup(f, &o)
			out := mustRun(t, f, o)
			assertContains(t, out, append(c.want, "tailscale serve --bg 4649", "http://127.0.0.1:4649/#t=TOKEN1")...)
			if !f.ran("systemctl enable --now") {
				t.Fatal("常駐はさせる")
			}
			if c.name != "serve に失敗" && f.ran("tailscale serve --bg") {
				t.Fatal(f.commands)
			}
		})
	}
}

// 443 番の `/` をほかのサービスが使っていたら上書きせず、空いたポートを案内する（#98）
func TestServeDoesNotOverwriteOtherService(t *testing.T) {
	f := newLinux()
	f.setRule(rule{prefix: "tailscale serve status", ok: true, output: serveOther443})
	out := mustRun(t, f, opts())
	if f.ran("tailscale serve --bg") {
		t.Fatal(f.commands)
	}
	assertContains(t, out, "443 番", "ほかのサービス", "--serve-port 8443", "sudo tailscale serve --bg --https=8443 http://127.0.0.1:4649", "http://127.0.0.1:4649/#t=TOKEN1")
	if !f.ran("systemctl enable --now") {
		t.Fatal("常駐はさせる")
	}
}

func TestServeOnChosenPort(t *testing.T) {
	f := newLinux()
	f.setRule(rule{prefix: "tailscale serve status", ok: true, output: serveOther443})
	o := opts()
	o.ServePort = 8443
	out := mustRun(t, f, o)
	if !f.ran("tailscale serve --bg --https=8443 http://127.0.0.1:4649") {
		t.Fatal(f.commands)
	}
	assertContains(t, out, "https://box.tail1234.ts.net:8443/#t=TOKEN1")
}

// すでに Remoru を公開しているなら、同じ設定でもう一度 serve する（何度実行しても壊れない）
func TestServeAgainWhenAlreadyOurs(t *testing.T) {
	f := newLinux()
	f.setRule(rule{prefix: "tailscale serve status", ok: true, output: `{"TCP":{"443":{"HTTPS":true}},"Web":{"box.tail1234.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:4649"}}}}}`})
	out := mustRun(t, f, opts())
	if !f.ran("tailscale serve --bg 4649") {
		t.Fatal(f.commands)
	}
	assertContains(t, out, "https://box.tail1234.ts.net/#t=TOKEN1")
}

func TestServeStatusUnreadable(t *testing.T) {
	f := newLinux()
	f.setRule(rule{prefix: "tailscale serve status", output: "permission denied"})
	out := mustRun(t, f, opts())
	if f.ran("tailscale serve --bg") {
		t.Fatal(f.commands)
	}
	assertContains(t, out, "上書きしない", "sudo tailscale serve --bg 4649", "http://127.0.0.1:4649/#t=TOKEN1")
}

func TestServePortMustDifferFromPort(t *testing.T) {
	f := newLinux()
	o := opts()
	o.ServePort = 4649
	if _, err := Run(f, o); err == nil || !strings.Contains(err.Error(), "--serve-port") {
		t.Fatal(err)
	}
	if !f.nothingChanged() {
		t.Fatal(f.commands)
	}
}

// ---- WSL2 ----

func TestWSL2RegistersTaskAndWarnsAboutSleep(t *testing.T) {
	f := newWSL2()
	out := mustRun(t, f, opts())
	i := f.position("schtasks.exe")
	if i < 0 {
		t.Fatal("schtasks.exe を呼ばない")
	}
	assertContains(t, f.commands[i], "/Create", "Remoru Host (WSL)", "ONLOGON", "conhost.exe --headless wsl.exe -d Ubuntu --exec /bin/sleep infinity", "/F")
	assertContains(t, out, "スリープ", "https://box.tail1234.ts.net/#t=TOKEN1")

	f = newWSL2()
	o := opts()
	o.NoWSLTask = true
	out = mustRun(t, f, o)
	if f.ran("schtasks.exe") {
		t.Fatal("--no-wsl-task なのに登録した")
	}
	assertContains(t, out, "スリープ")
}

func TestWSL2TaskFailureContinues(t *testing.T) {
	for _, r := range []rule{{prefix: "schtasks.exe", output: "Access is denied"}, {prefix: "schtasks.exe", missing: true}} {
		f := newWSL2()
		f.setRule(r)
		out := mustRun(t, f, opts())
		assertContains(t, out, `schtasks.exe /Create /TN "Remoru Host (WSL)"`, "https://box.tail1234.ts.net/#t=TOKEN1")
		if !f.ran("systemctl enable --now") {
			t.Fatal(f.commands)
		}
	}
	f := newWSL2()
	delete(f.env, "WSL_DISTRO_NAME")
	out := mustRun(t, f, opts())
	if f.ran("schtasks.exe") {
		t.Fatal(f.commands)
	}
	assertContains(t, out, "schtasks.exe /Create", "<ディストロ名>")
}

// ---- 冪等 ----

func TestSecondRunReusesTokenAndDoesNotRestart(t *testing.T) {
	f := newLinux()
	first := mustRun(t, f, opts())
	f.commands = nil
	second := mustRun(t, f, opts())
	if f.tokensGen != 1 || len(f.userSteps) != 2 {
		t.Fatal(f.tokensGen, f.userSteps)
	}
	assertContains(t, first, "TOKEN1")
	assertContains(t, second, "TOKEN1")
	if f.ran("systemctl restart") || !f.ran("systemctl enable --now remoru.service") || len(f.writes) != 1 {
		t.Fatal(f.commands, len(f.writes))
	}
}

func TestChangedUnitRestartsService(t *testing.T) {
	f := newLinux()
	mustRun(t, f, opts())
	f.commands = nil
	o := opts()
	o.Port = 5000
	mustRun(t, f, o)
	if r := f.position("systemctl restart remoru.service"); r < 0 || f.position("systemctl daemon-reload") > r {
		t.Fatal(f.commands)
	}
}

func TestRevokedTokenIsNotReissued(t *testing.T) {
	f := newLinux()
	f.files["/home/alice/.local/share/remoru/token"] = ""
	out := mustRun(t, f, opts())
	if f.tokensGen != 0 {
		t.Fatal("作り直した")
	}
	assertContains(t, out, "token --reissue")
	if strings.Contains(out, "#t=") {
		t.Fatal("失効中にリンクを出した")
	}
}

// ---- 失敗 ----

func TestSystemctlFailureAbortsWithoutToken(t *testing.T) {
	f := newLinux()
	f.setRule(rule{prefix: "systemctl enable", output: "denied"})
	err := mustFail(t, f, opts())
	assertContains(t, err.Error(), "systemctl enable", "denied")
	if strings.Contains(err.Error(), "TOKEN1") {
		t.Fatal("エラーにトークンが出た")
	}
}

func TestFailedApplyRestoresPreviousUnit(t *testing.T) {
	for _, failing := range []string{"systemctl restart", "systemctl daemon-reload"} {
		f := newLinux()
		mustRun(t, f, opts())
		before, _ := f.unit()
		f.commands = nil
		o := opts()
		o.Port = 5000
		f.setRule(rule{prefix: failing, output: "busy"})
		mustFail(t, f, o)
		if u, _ := f.unit(); u != before {
			t.Fatalf("%s: 旧 unit に戻していない", failing)
		}
		// 直ったあとの再実行で反映まで進む
		f.rules = f.rules[1:]
		f.commands = nil
		mustRun(t, f, o)
		if !f.ran("systemctl restart remoru.service") {
			t.Fatalf("%s: 再実行で restart しない: %v", failing, f.commands)
		}
		u, _ := f.unit()
		assertContains(t, u, "REMORU_PORT=5000")
	}
}

func TestRunningServiceKeepsConfig(t *testing.T) {
	// 稼働中に別の --repos-root を指定すると、何も変えずに中断する
	f := newLinux()
	f.setRule(rule{prefix: "systemctl is-active", ok: true})
	o := opts()
	o.ReposRoot = "/srv/new-repos"
	err := mustFail(t, f, o)
	assertContains(t, err.Error(), "systemctl stop remoru")
	if !f.nothingChanged() {
		t.Fatal(f.commands)
	}

	// 同じ値なら通り、DB の設定は書かない
	f = newLinux()
	o.ReposRoot = "/srv/repos"
	mustRun(t, f, o)
	f.setRule(rule{prefix: "systemctl is-active", ok: true})
	f.commands = nil
	out := mustRun(t, f, o)
	if !f.ran("as-user alice host install-user-step --data-dir /home/alice/.local/share/remoru --repos-root /srv/repos --service-running --repos-root-explicit") {
		t.Fatal(f.commands)
	}
	assertContains(t, out, "DB の設定は書き換えていません")

	// --repos-root を付けなければ確かめない（設定も書かない）
	f = newLinux()
	f.setRule(rule{prefix: "systemctl is-active", ok: true})
	mustRun(t, f, opts())
	if f.ran("as-user alice host install-user-step --data-dir /home/alice/.local/share/remoru --repos-root /home/alice/remoru/repos --service-running --repos-root-explicit") ||
		len(f.configs) != 0 {
		t.Fatal(f.commands, f.configs)
	}
}

func TestUserStepFailures(t *testing.T) {
	f := newLinux()
	f.userStepErr = "権限がありません"
	assertContains(t, mustFail(t, f, opts()).Error(), "権限がありません")
	if _, ok := f.unit(); ok || f.ran("systemctl daemon-reload") {
		t.Fatal("準備の失敗のあとに unit へ進んだ")
	}

	f = newLinux()
	f.setRule(rule{prefix: "as-user alice", missing: true})
	assertContains(t, mustFail(t, f, opts()).Error(), "runuser")
	if _, ok := f.unit(); ok {
		t.Fatal("unit を書いた")
	}

	// 読めない出力はエラーに載せない（トークンが入っているかもしれない）
	f = newLinux()
	f.setRule(rule{prefix: "as-user alice", ok: true, output: "SECRETTOKEN garbage\n"})
	if err := mustFail(t, f, opts()); strings.Contains(err.Error(), "SECRETTOKEN") {
		t.Fatal(err)
	}
}

func TestRootTouchesOnlyTheUnit(t *testing.T) {
	f := newLinux()
	o := opts()
	o.DataDir, o.ReposRoot = "/home/alice/data", "/home/alice/remoru/repos"
	mustRun(t, f, o)
	for _, w := range f.writes {
		if w.path != UnitPath {
			t.Fatal(w.path)
		}
	}
	for _, c := range f.commands {
		if strings.Contains(c, "chown") || strings.Contains(c, "chmod") {
			t.Fatal(c)
		}
	}
}
