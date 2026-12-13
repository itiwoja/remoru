package install

import (
	"encoding/json/v2"
	"io/fs"
	"os/exec"
	"slices"
	"strings"
	"sync"
)

// rule はコマンドの前方一致に対する偽の結果。
type rule struct {
	prefix  string
	ok      bool
	output  string // ok なら stdout、そうでなければ stderr
	missing bool   // 起動できない
}

const (
	tsRunning   = `{"BackendState":"Running","Self":{"DNSName":"box.tail1234.ts.net."}}`
	tsLoggedOut = `{"BackendState":"NeedsLogin","Self":{"DNSName":""}}`
	// 443 番の `/` を別のサービス（8123 番）に使っている `tailscale serve status --json`
	serveOther443 = `{"TCP":{"443":{"HTTPS":true}},"Web":{"box.tail1234.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:8123"}}}}}`
)

type write struct {
	path, contents string
	mode           fs.FileMode
}

// fakeSystem は記録するだけで実際には何もしない System。
type fakeSystem struct {
	mu       sync.Mutex
	env      map[string]string
	files    map[string]string
	existing map[string]bool
	root     bool
	exe      string
	rules    []rule
	// 記録
	writes    []write
	commands  []string
	userSteps [][2]string       // (data_dir, repos_root)
	configs   map[string]string // データディレクトリごとの config.repos_root
	tokensGen int
	// 実行者側ステップを失敗させる
	userStepErr string
}

// newLinux は素の Linux（systemd 稼働、root、sudo 経由の alice）。pi・opencode・claude は alice の PATH にある。
func newLinux() *fakeSystem {
	f := &fakeSystem{
		env:      map[string]string{"SUDO_USER": "alice", "PATH": "/usr/sbin:/usr/bin"},
		files:    map[string]string{},
		existing: map[string]bool{"/run/systemd/system": true},
		root:     true,
		exe:      "/usr/local/bin/remoru",
		configs:  map[string]string{},
	}
	f.files["/proc/version"] = "Linux version 6.1.0 (gcc)"
	f.files["/proc/1/comm"] = "systemd\n"
	f.files["/etc/passwd"] = "root:x:0:0:root:/root:/bin/bash\nalice:x:1000:1000:Alice:/home/alice:/bin/bash\n"
	for _, t := range []string{"pi", "opencode", "claude"} {
		f.existing["/home/alice/.local/bin/"+t] = true
	}
	f.rules = []rule{
		{prefix: "sudo -u alice -i printenv PATH", ok: true, output: "/home/alice/.local/bin:/usr/bin\n"},
		{prefix: "tailscale status", ok: true, output: tsRunning},
		{prefix: "tailscale serve status", ok: true, output: "{}"},
		{prefix: "systemctl is-active"}, // 既定は「動いていない」
	}
	return f
}

// newWSL2 は WSL2（systemd 有効、ディストロ名 Ubuntu）。
func newWSL2() *fakeSystem {
	f := newLinux()
	f.files["/proc/version"] = "Linux version 5.15.153.1-microsoft-standard-WSL2"
	f.existing["/proc/sys/fs/binfmt_misc/WSLInterop"] = true
	f.env["WSL_DISTRO_NAME"] = "Ubuntu"
	return f
}

func (f *fakeSystem) setRule(r rule) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.rules = append([]rule{r}, f.rules...)
}

func (f *fakeSystem) ran(prefix string) bool {
	f.mu.Lock()
	defer f.mu.Unlock()
	return slices.ContainsFunc(f.commands, func(c string) bool { return strings.HasPrefix(c, prefix) })
}

func (f *fakeSystem) position(prefix string) int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return slices.IndexFunc(f.commands, func(c string) bool { return strings.HasPrefix(c, prefix) })
}

func (f *fakeSystem) unit() (string, bool) {
	f.mu.Lock()
	defer f.mu.Unlock()
	u, ok := f.files[UnitPath]
	return u, ok
}

// nothingChanged は読むだけのコマンドしか呼ばず、何も書いていないか。実行者側ステップは
// 呼んでいても、何も作らずに断った（userSteps に記録が無い）ならよい。
func (f *fakeSystem) nothingChanged() bool {
	f.mu.Lock()
	defer f.mu.Unlock()
	if len(f.userSteps) > 0 || len(f.writes) > 0 {
		return false
	}
	for _, c := range f.commands {
		if !strings.HasPrefix(c, "sudo -u") && !strings.HasPrefix(c, "as-user") &&
			!strings.HasPrefix(c, "tailscale status") && !strings.HasPrefix(c, "tailscale serve status") && !strings.HasPrefix(c, "systemctl is-active") {
			return false
		}
	}
	return true
}

func (f *fakeSystem) Getenv(name string) string {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.env[name]
}

func (f *fakeSystem) ReadFile(path string) (string, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if s, ok := f.files[path]; ok {
		return s, nil
	}
	return "", fs.ErrNotExist
}

func (f *fakeSystem) Exists(path string) bool {
	f.mu.Lock()
	defer f.mu.Unlock()
	_, ok := f.files[path]
	return ok || f.existing[path]
}

func (f *fakeSystem) IsRoot() bool { return f.root }

func (f *fakeSystem) Executable() (string, error) { return f.exe, nil }

func (f *fakeSystem) WriteFile(path, contents string, mode fs.FileMode) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.writes = append(f.writes, write{path, contents, mode})
	f.files[path] = contents
	return nil
}

func (f *fakeSystem) Run(name string, args ...string) (CmdOutput, error) {
	return f.exec(strings.Join(append([]string{name}, args...), " "))
}

func (f *fakeSystem) exec(line string) (CmdOutput, error) {
	f.mu.Lock()
	f.commands = append(f.commands, line)
	i := slices.IndexFunc(f.rules, func(r rule) bool { return strings.HasPrefix(line, r.prefix) })
	var r rule
	if i >= 0 {
		r = f.rules[i]
	}
	f.mu.Unlock()
	switch {
	case i < 0:
		return CmdOutput{Success: true}, nil
	case r.missing:
		return CmdOutput{}, exec.ErrNotFound
	case r.ok:
		return CmdOutput{Success: true, Stdout: r.output}, nil
	}
	return CmdOutput{Stderr: r.output}, nil
}

// RunAsUser の記録は `as-user <名前> <引数>` の 1 行。規則が無ければ、
// 実行者側ステップの結果（トークンの発行・使い回し、DB の設定）を真似る。
func (f *fakeSystem) RunAsUser(u User, args ...string) (CmdOutput, error) {
	line := "as-user " + u.Name + " " + strings.Join(args, " ")
	f.mu.Lock()
	hasRule := slices.ContainsFunc(f.rules, func(r rule) bool { return strings.HasPrefix(line, r.prefix) })
	f.mu.Unlock()
	if hasRule {
		return f.exec(line)
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	f.commands = append(f.commands, line)
	arg := func(flag string) string {
		if i := slices.Index(args, flag); i >= 0 && i+1 < len(args) {
			return args[i+1]
		}
		return ""
	}
	dataDir, repos := arg("--data-dir"), arg("--repos-root")
	running := slices.Contains(args, "--"+FlagServiceRunning)
	explicit := slices.Contains(args, "--"+FlagReposRootExplicit)
	if running && explicit && f.configs[dataDir] != repos {
		return CmdOutput{Stderr: "サービスが稼働中のため --repos-root を変えられません。`sudo systemctl stop remoru` してからやり直してください"}, nil
	}
	if f.userStepErr != "" {
		return CmdOutput{Stderr: f.userStepErr}, nil
	}
	f.userSteps = append(f.userSteps, [2]string{dataDir, repos})
	var res UserStepResult
	tokenPath := dataDir + "/token"
	switch raw, ok := f.files[tokenPath]; {
	case ok && strings.TrimSpace(raw) == "":
	case ok:
		t := strings.TrimSpace(raw)
		res.Token = &t
	default:
		f.tokensGen++
		t := "TOKEN" + string(rune('0'+f.tokensGen))
		f.files[tokenPath] = t + "\n"
		res.Token = &t
	}
	if !running {
		f.configs[dataDir] = repos
		res.ConfigSaved = true
	}
	b, _ := json.Marshal(res)
	return CmdOutput{Success: true, Stdout: string(b) + "\n"}, nil
}
