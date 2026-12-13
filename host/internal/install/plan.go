package install

import (
	"encoding/json/v2"
	"errors"
	"fmt"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
)

// WSLTaskName は Windows のタスクスケジューラに登録する名前（設計書「導入」の 5）。
const WSLTaskName = "Remoru Host (WSL)"

// User は /etc/passwd の 1 行。
type User struct {
	Name     string
	UID, GID int
	Home     string
}

// parsePasswdEntry は /etc/passwd（`name:x:uid:gid:gecos:home:shell`）から name の行を読む。
func parsePasswdEntry(passwd, name string) (User, bool) {
	for line := range strings.Lines(passwd) {
		f := strings.Split(strings.TrimRight(line, "\n"), ":")
		if len(f) < 7 || f[0] != name || f[5] == "" {
			continue
		}
		uid, err1 := strconv.Atoi(f[2])
		gid, err2 := strconv.Atoi(f[3])
		if err1 != nil || err2 != nil {
			continue
		}
		return User{Name: name, UID: uid, GID: gid, Home: f[5]}, true
	}
	return User{}, false
}

// loginPathFromOutput はログインシェルが出した PATH。rc ファイルの余計な出力があっても最後の空でない行を使う。
func loginPathFromOutput(stdout string) (string, bool) {
	lines := strings.Split(stdout, "\n")
	for _, l := range slices.Backward(lines) {
		if l := strings.TrimSpace(l); l != "" {
			return l, true
		}
	}
	return "", false
}

type paths struct {
	dataDir, reposRoot string
}

// resolvePaths は設計書「配置」の既定（~/.local/share/remoru、~/remoru/repos）か、指定された絶対パス。
// 同じ場所や入れ子は断る（実行者側ステップが 0700 と 0755 で作るので上書きし合う）。
func resolvePaths(home, dataDir, reposRoot string) (paths, error) {
	if !filepath.IsAbs(home) {
		return paths{}, fmt.Errorf("ホームが絶対パスではありません: %s", home)
	}
	abs := func(flag, p, def string) (string, error) {
		if p == "" {
			return def, nil
		}
		if slices.Contains(strings.Split(p, "/"), "..") {
			return "", fmt.Errorf("%s に .. は使えません: %s", flag, p)
		}
		if !filepath.IsAbs(p) {
			return "", fmt.Errorf("%s は絶対パスで指定してください: %s", flag, p)
		}
		return filepath.Clean(p), nil
	}
	d, err := abs("--data-dir", dataDir, filepath.Join(home, ".local", "share", "remoru"))
	if err != nil {
		return paths{}, err
	}
	r, err := abs("--repos-root", reposRoot, filepath.Join(home, "remoru", "repos"))
	if err != nil {
		return paths{}, err
	}
	if isWithin(d, r) || isWithin(r, d) {
		return paths{}, fmt.Errorf("--data-dir（%s）と --repos-root（%s）は、同じ場所や一方が他方の中にならないようにしてください", d, r)
	}
	return paths{dataDir: d, reposRoot: r}, nil
}

// toolNotices は pi・opencode・claude が実行者の PATH に無いときの案内。pi は既定のハーネスなので強めに出す。
func toolNotices(loginPath string, exists func(string) bool) []string {
	found := func(cmd string) bool {
		for _, d := range strings.Split(loginPath, ":") {
			if d != "" && exists(filepath.Join(d, cmd)) {
				return true
			}
		}
		return false
	}
	var out []string
	if !found("pi") {
		out = append(out, "【重要】pi が実行者の PATH に見つかりません。既定のハーネスなので、入れるまで AI の会話が始められません。入れ方の例: npm install -g @mariozechner/pi-coding-agent")
	}
	if !found("opencode") {
		out = append(out, "opencode が見つかりません。使うなら入れてください。入れ方の例: npm install -g opencode-ai")
	}
	if !found("claude") {
		out = append(out, "claude が見つかりません。使うなら入れてください。入れ方の例: npm install -g @anthropic-ai/claude-code")
	}
	return out
}

type tailscaleState int

const (
	tailscaleNotInstalled tailscaleState = iota // コマンドが無い（起動できない）
	tailscaleNotLoggedIn                        // 入っているがログインしていない・止まっている・出力を読めない
	tailscaleLoggedIn
)

// parseTailscaleStatus は `tailscale status --json` の結果から状態と https://<DNS 名> を決める。
// BackendState が Running で DNS 名があればログイン済み。
func parseTailscaleStatus(out CmdOutput, err error) (tailscaleState, string) {
	if err != nil {
		return tailscaleNotInstalled, ""
	}
	if !out.Success {
		return tailscaleNotLoggedIn, ""
	}
	var st struct {
		BackendState string
		Self         struct{ DNSName string }
	}
	if json.Unmarshal([]byte(out.Stdout), &st) != nil {
		return tailscaleNotLoggedIn, ""
	}
	name := strings.TrimRight(st.Self.DNSName, ".")
	if st.BackendState != "Running" || name == "" {
		return tailscaleNotLoggedIn, ""
	}
	return tailscaleLoggedIn, "https://" + name
}

func wslCommand(distro string) string {
	if strings.ContainsAny(distro, " \t") {
		distro = `"` + distro + `"`
	}
	return "conhost.exe --headless wsl.exe -d " + distro + " --exec /bin/sleep infinity"
}

// schtasksArgs は schtasks.exe の引数。ログオン時に、ウィンドウなし（conhost --headless）で WSL2 を
// 起こし続ける。同名のタスクがあれば /F で置き換える（2 回目の実行でも壊れない）。
func schtasksArgs(distro string) []string {
	return []string{"/Create", "/TN", WSLTaskName, "/SC", "ONLOGON", "/TR", wslCommand(distro), "/F"}
}

// schtasksManualCommand は登録に失敗したとき、利用者が Windows 側で貼れるコマンド。
func schtasksManualCommand(distro string) string {
	tr := strings.ReplaceAll(wslCommand(distro), `"`, `\"`)
	return fmt.Sprintf(`schtasks.exe /Create /TN "%s" /SC ONLOGON /TR "%s" /F`, WSLTaskName, tr)
}

// hasControlChars は改行などの制御文字を含むか。unit の行を足して設定を注入できるので、埋め込む値は事前に弾く。
func hasControlChars(s string) bool {
	return strings.ContainsFunc(s, func(r rune) bool { return r < 0x20 || r == 0x7f || (r >= 0x80 && r < 0xa0) })
}

var errNotUTF8 = errors.New("UTF-8 の文字だけで指定してください")
