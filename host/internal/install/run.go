package install

import (
	"encoding/json/v2"
	"errors"
	"fmt"
	"slices"
	"strconv"
	"strings"
	"unicode/utf8"
)

// defaultPath はログインシェルの PATH も今の PATH も使えないときの PATH。
const defaultPath = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"

// Options は `remoru host install` の指定。
type Options struct {
	Port      int    // 0 なら指定なし（DefaultPort を使い、unit に書かない）
	DataDir   string // 空なら既定
	ReposRoot string // 空なら既定
	// NoServe は tailscale serve だけを省く（サービスは enable --now で起動する）。公開するコマンドを表示する
	NoServe bool
	// ServePort は tailscale serve で公開する HTTPS のポート。0 なら DefaultServePort（443）
	ServePort int
	NoWSLTask bool
	// DefaultPort は REMORU_PORT の既定
	DefaultPort int
}

// UserStepResult は実行者側ステップが標準出力の 1 行（JSON）で root 側へ返す結果。
type UserStepResult struct {
	// Token は表示するトークン。失効済み（空ファイル）なら nil（作り直さない）
	Token *string `json:"token"`
	// ConfigSaved は DB に設定を書いたか。サービスの稼働中は書かない
	ConfigSaved bool `json:"configSaved"`
}

// 実行者側ステップ（隠しサブコマンド `remoru host install-user-step`）の引数。
const (
	UserStepCommand       = "install-user-step"
	FlagServiceRunning    = "service-running"
	FlagReposRootExplicit = "repos-root-explicit"
)

func systemctl(sys System, args ...string) error {
	shown := "systemctl " + strings.Join(args, " ")
	out, err := sys.Run("systemctl", args...)
	if err != nil {
		return fmt.Errorf("`%s` を実行できません: %w", shown, err)
	}
	if !out.Success {
		return fmt.Errorf("`%s` に失敗しました: %s", shown, strings.TrimSpace(out.Stderr))
	}
	return nil
}

// runUserStep は実行者として install-user-step を呼び、標準出力の JSON 1 行（トークンを含む）を読む。
// エラー文には標準出力を載せない（トークンを出さないため）。
func runUserStep(sys System, u User, p paths, running, explicit bool) (UserStepResult, error) {
	args := []string{"host", UserStepCommand, "--data-dir", p.dataDir, "--repos-root", p.reposRoot}
	if running {
		args = append(args, "--"+FlagServiceRunning)
	}
	if explicit {
		args = append(args, "--"+FlagReposRootExplicit)
	}
	out, err := sys.RunAsUser(u, args...)
	if err != nil {
		return UserStepResult{}, fmt.Errorf("%s として実行ファイルを再実行できません（runuser・setpriv・sudo のどれも使えない、または実行ファイルを実行できません）: %w", u.Name, err)
	}
	if !out.Success {
		return UserStepResult{}, fmt.Errorf("%s の権限での準備（データディレクトリ・DB・トークン）に失敗しました: %s", u.Name, strings.TrimSpace(out.Stderr))
	}
	for _, line := range slices.Backward(strings.Split(out.Stdout, "\n")) {
		var r UserStepResult
		if strings.HasPrefix(line, "{") && json.Unmarshal([]byte(line), &r) == nil {
			return r, nil
		}
	}
	return UserStepResult{}, errors.New("実行者側の準備の結果を読めませんでした")
}

// Run は設計書「導入」の手順を行い、利用者に見せる行を返す。
func Run(sys System, opts Options) ([]string, error) {
	var out []string

	// 1. 環境を調べる（問題があれば何も変えずに中断）
	facts := collectFacts(sys)
	if err := checkEnvironment(facts); err != nil {
		return nil, err
	}
	passwd, err := sys.ReadFile("/etc/passwd")
	if err != nil {
		return nil, fmt.Errorf("/etc/passwd を読めません: %w", err)
	}
	u, ok := parsePasswdEntry(passwd, facts.sudoUser)
	if !ok {
		return nil, fmt.Errorf("ユーザー %s が /etc/passwd に見つかりません", facts.sudoUser)
	}
	exe, err := sys.Executable()
	if err != nil {
		return nil, fmt.Errorf("実行ファイルのパスを取れません: %w", err)
	}
	// UTF-8 でない値は、実行者側へ渡す値と unit に書く値が食い違うので受け付けない。
	// unit に埋め込む値に改行などがあると設定を注入できるので、あわせて副作用の前に弾く
	for _, v := range []struct{ label, value string }{
		{"--data-dir", opts.DataDir}, {"--repos-root", opts.ReposRoot}, {"実行ファイルのパス", exe},
	} {
		if !utf8.ValidString(v.value) {
			return nil, fmt.Errorf("%s は%w: %q", v.label, errNotUTF8, v.value)
		}
		if hasControlChars(v.value) {
			return nil, fmt.Errorf("%s に改行などの制御文字は使えません", v.label)
		}
	}
	p, err := resolvePaths(u.Home, opts.DataDir, opts.ReposRoot)
	if err != nil {
		return nil, err
	}
	if underMnt(p.dataDir) {
		return nil, errMntPath("--data-dir", p.dataDir)
	}
	if underMnt(p.reposRoot) {
		return nil, errMntPath("--repos-root", p.reposRoot)
	}
	if opts.Port < 0 || opts.Port > 65535 {
		return nil, errors.New("--port には 1〜65535 を指定してください")
	}
	port := opts.Port
	if port == 0 {
		port = opts.DefaultPort
	}
	if opts.ServePort < 0 || opts.ServePort > 65535 {
		return nil, errors.New("--serve-port には 1〜65535 を指定してください")
	}
	servePort := opts.ServePort
	if servePort == 0 {
		servePort = DefaultServePort
	}
	if servePort == port {
		// tailscale serve は Tailscale の IPv4 の同じ番号で待ち受けるので、Remoru の待ち受けとぶつかる
		return nil, fmt.Errorf("--serve-port（%d）は待ち受けるポートと別の番号にしてください", servePort)
	}

	// 稼働中の serve が使っている設定（config.repos_root）は書き換えない。--repos-root が
	// 違うかどうかは、実行者のデータを読める実行者側ステップが何も作る前に確かめる
	active, _ := sys.Run("systemctl", "is-active", "--quiet", UnitName)
	running := active.Success

	// 実行者のログインシェルの PATH（nvm や ~/.local/bin の CLI を systemd からも見つけるため）
	loginPath := ""
	if o, err := sys.Run("sudo", "-u", u.Name, "-i", "printenv", "PATH"); err == nil && o.Success {
		if l, ok := loginPathFromOutput(o.Stdout); ok && !hasControlChars(l) {
			loginPath = l
		}
	}
	if loginPath == "" {
		// 今の PATH も unit に書く値なので検査する（制御文字があれば安全な既定値にする）
		cur := sys.Getenv("PATH")
		what := "今の PATH"
		if cur == "" || hasControlChars(cur) {
			cur, what = defaultPath, "既定の PATH（今の PATH が空か、使えない文字があったため）"
		}
		out = append(out, fmt.Sprintf("警告: %s のログインシェルの PATH を取れなかったので、%s を unit に書きます。pi などが見つからないときは unit の Environment=PATH= を直してください", u.Name, what))
		loginPath = cur
	}
	out = append(out, toolNotices(loginPath, sys.Exists)...)

	// 2〜3. データディレクトリ・リポジトリ置き場・DB の設定・トークンは、実行者の権限で行う。
	// root は実行者のパスに触れず（chown もしない）、実行ファイルを実行者として再実行して結果だけ受け取る
	step, err := runUserStep(sys, u, p, running, opts.ReposRoot != "")
	if err != nil {
		return nil, err
	}
	if !step.ConfigSaved {
		out = append(out, "サービスが稼働中のため、DB の設定は書き換えていません（前回の設定のままです）。変えるときは `sudo systemctl stop remoru` してからやり直してください")
	}

	// 4. unit を書き、systemd に読ませて起動する
	unitDataDir := ""
	if opts.DataDir != "" {
		unitDataDir = p.dataDir
	}
	unit, err := unitText(u.Name, exe, loginPath, opts.Port, unitDataDir)
	if err != nil {
		return nil, err
	}
	prev, prevErr := sys.ReadFile(UnitPath)
	hadPrev := prevErr == nil
	changed := hadPrev && prev != unit
	if !hadPrev || changed {
		if err := sys.WriteFile(UnitPath, unit, 0o644); err != nil {
			return nil, fmt.Errorf("%s: %w", UnitPath, err)
		}
	}
	if err := applyUnit(sys, changed); err != nil {
		// 反映できなかったら旧 unit に戻す。戻さないと、同じ指定で再実行しても「unit は変わっていない」と
		// みなされ、稼働中のサービスが再起動されないまま成功してしまう
		if changed && sys.WriteFile(UnitPath, prev, 0o644) == nil {
			systemctl(sys, "daemon-reload")
		}
		return nil, err
	}
	out = append(out, "サービス "+UnitName+" を起動しました")

	if step.Token != nil {
		out = append(out, "トークン: "+*step.Token)
	} else {
		out = append(out, "トークンは失効済みです（作り直していません）。`remoru host token --reissue` で再発行してください")
	}
	var vars []string
	if opts.DataDir != "" {
		vars = append(vars, "REMORU_DATA_DIR="+p.dataDir)
	}
	if opts.Port != 0 {
		vars = append(vars, "REMORU_PORT="+strconv.Itoa(opts.Port))
	}
	if len(vars) > 0 {
		out = append(out, fmt.Sprintf("unit に %s を書きました。`remoru host token` などを手で実行するときも同じ環境変数を付けてください", strings.Join(vars, " ")))
	}

	// 5. tailscale serve
	serveLines, httpsOrigin := runServe(sys, opts.NoServe, servePort, port)
	out = append(out, serveLines...)

	// 6. WSL2 のタスク（失敗しても続ける）
	wsl2 := facts.platform == PlatformWSL2
	if wsl2 && !opts.NoWSLTask {
		if facts.distro == "" {
			out = append(out, "警告: WSL のディストロ名（WSL_DISTRO_NAME）が分からないため、Windows のタスクを登録していません。Windows 側で手で登録してください: "+schtasksManualCommand("<ディストロ名>"))
		} else if o, err := sys.Run("schtasks.exe", schtasksArgs(facts.distro)...); err == nil && o.Success {
			out = append(out, "Windows のタスク「"+WSLTaskName+"」を登録しました（ログオン時に WSL2 を起こして止めません）")
		} else {
			reason := strings.TrimSpace(o.Stderr + o.Stdout)
			if err != nil {
				reason = err.Error()
			}
			out = append(out, fmt.Sprintf("警告: Windows のタスクを登録できませんでした（%s）。常駐は続けます。Windows 側の PowerShell（必要なら管理者）で手で登録してください: %s", reason, schtasksManualCommand(facts.distro)))
		}
	}

	// 7. Web リンク
	if step.Token != nil {
		origin := httpsOrigin
		if origin == "" {
			origin = "http://127.0.0.1:" + strconv.Itoa(port)
		}
		out = append(out, "Web リンク: "+origin+"/#t="+*step.Token, "このリンクにはトークンが含まれます。人に送らないでください。")
	}
	if wsl2 {
		out = append(out, "WSL2 は Windows のスリープ中は止まります。常に使うなら Windows の電源設定でスリープを切ってください")
	}
	return out, nil
}

// runServe は tailscale serve で HTTPS の servePort を 127.0.0.1:<port> へ向ける。servePort の `/` を
// すでにほかのサービスが使っていれば上書きせず、別のポートで公開する方法を示す。公開できたら入口を返す。
func runServe(sys System, noServe bool, servePort, port int) ([]string, string) {
	serveCmd := serveCommand(servePort, port)
	if noServe {
		return []string{"--no-serve のため tailscale serve は実行していません。公開するには: sudo " + serveCmd}, ""
	}
	state, origin := parseTailscaleStatus(sys.Run("tailscale", "status", "--json"))
	switch state {
	case tailscaleNotInstalled:
		return []string{"tailscale が見つかりません。入れてログインしたあと、次を実行してください: sudo " + serveCmd}, ""
	case tailscaleNotLoggedIn:
		return []string{"tailscale にログインしていません。`sudo tailscale up` でログインしたあと、次を実行してください: sudo " + serveCmd}, ""
	}
	st, err := sys.Run("tailscale", "serve", "status", "--json")
	cfg, ok := parseServeConfig(st.Stdout)
	if err != nil || !st.Success || !ok {
		return []string{"警告: `tailscale serve status --json` を読めなかったので、既存の公開の設定を上書きしないよう tailscale serve は実行していません。`tailscale serve status` で確かめてから、手で実行してください: sudo " + serveCmd}, ""
	}
	if cfg.use(servePort, port) == portOther {
		line := fmt.Sprintf("警告: Tailscale の HTTPS の %d 番は、ほかのサービスが使っています。上書きしないよう tailscale serve は実行していません。", servePort)
		if alt := cfg.freeServePort(port); alt != 0 {
			line += fmt.Sprintf("別のポートで公開するには `sudo remoru host install --serve-port %d`（ほかのオプションは前回と同じ）でやり直すか、次を実行してください: sudo %s", alt, serveCommand(alt, port))
		} else {
			line += "空いている HTTPS のポートを --serve-port で指定してやり直してください"
		}
		return []string{line}, ""
	}
	o, err := sys.Run("tailscale", serveArgs(servePort, port)...)
	if err != nil || !o.Success {
		reason := strings.TrimSpace(o.Stderr)
		if err != nil {
			reason = err.Error()
		}
		return []string{fmt.Sprintf("警告: `%s` に失敗しました（%s）。Tailscale の管理画面で MagicDNS と HTTPS 証明書が有効か確かめ、手で実行してください: sudo %s", serveCmd, reason, serveCmd)}, ""
	}
	return []string{"`" + serveCmd + "` を実行しました"}, httpsOrigin(strings.TrimPrefix(origin, "https://"), servePort)
}

// applyUnit は unit を systemd に読ませて起動する。稼働中のサービスは unit が変わっても自分では読み直さないので再起動する。
func applyUnit(sys System, changed bool) error {
	if err := systemctl(sys, "daemon-reload"); err != nil {
		return err
	}
	if err := systemctl(sys, "enable", "--now", UnitName); err != nil {
		return err
	}
	if changed {
		return systemctl(sys, "restart", UnitName)
	}
	return nil
}
