package cli

import (
	"context"
	"encoding/json/v2"
	"flag"
	"fmt"
	"io"
	"os"
	"path/filepath"

	"github.com/itiwoja/remoru/host/internal/install"
)

// Install は `remoru host install [--port] [--data-dir] [--repos-root] [--no-serve] [--serve-port] [--no-wsl-task]`。
func Install(args []string, sys install.System, stdout, stderr io.Writer) int {
	flags := flag.NewFlagSet("remoru host install", flag.ContinueOnError)
	flags.SetOutput(stderr)
	var o install.Options
	flags.IntVar(&o.Port, "port", 0, fmt.Sprintf("待ち受けるポート（既定 %d）。指定すると unit に REMORU_PORT を書く", DefaultPort))
	flags.StringVar(&o.DataDir, "data-dir", "", "データディレクトリ（既定 ~/.local/share/remoru）。指定すると unit に REMORU_DATA_DIR を書く")
	flags.StringVar(&o.ReposRoot, "repos-root", "", "リポジトリ置き場（既定 ~/remoru/repos）")
	flags.BoolVar(&o.NoServe, "no-serve", false, "tailscale serve だけをしない（サービスは常駐させる）")
	flags.IntVar(&o.ServePort, "serve-port", install.DefaultServePort, "tailscale serve で公開する HTTPS のポート（既定 443）。待ち受けるポートとは別の番号にする")
	flags.BoolVar(&o.NoWSLTask, "no-wsl-task", false, "WSL2 で Windows のタスクを登録しない")
	if !parseNoArgs(flags, args, stderr) {
		return 2
	}
	portGiven := false
	flags.Visit(func(f *flag.Flag) { portGiven = portGiven || f.Name == "port" })
	if portGiven && (o.Port < 1 || o.Port > 65535) {
		fmt.Fprintln(stderr, "--port には 1〜65535 を指定してください")
		return 2
	}
	if o.ServePort < 1 || o.ServePort > 65535 {
		fmt.Fprintln(stderr, "--serve-port には 1〜65535 を指定してください")
		return 2
	}
	o.DefaultPort = DefaultPort
	lines, err := install.Run(sys, o)
	if err != nil {
		fmt.Fprintln(stderr, "install を中断しました:", err)
		return 1
	}
	for _, l := range lines {
		fmt.Fprintln(stdout, l)
	}
	return 0
}

// InstallUserStep は隠しサブコマンド `remoru host install-user-step`。install が実行者の権限で呼び、
// 結果を JSON 1 行で標準出力へ返す。root で呼ばれたら何もしない（root が実行者のパスを作らないため）。
func InstallUserStep(args []string, stdout, stderr io.Writer) int {
	flags := flag.NewFlagSet("remoru host "+install.UserStepCommand, flag.ContinueOnError)
	flags.SetOutput(stderr)
	var o install.UserStepOptions
	flags.StringVar(&o.DataDir, "data-dir", "", "")
	flags.StringVar(&o.ReposRoot, "repos-root", "", "")
	flags.BoolVar(&o.ServiceRunning, install.FlagServiceRunning, false, "")
	flags.BoolVar(&o.ReposRootExplicit, install.FlagReposRootExplicit, false, "")
	if !parseNoArgs(flags, args, stderr) {
		return 2
	}
	if o.DataDir == "" || o.ReposRoot == "" {
		fmt.Fprintln(stderr, "--data-dir と --repos-root を指定してください")
		return 2
	}
	if os.Geteuid() == 0 {
		fmt.Fprintln(stderr, install.UserStepCommand+" は root では実行できません")
		return 1
	}
	o.DBPath = filepath.Join(o.DataDir, DBFileName)
	res, err := install.RunUserStep(context.Background(), o)
	if err != nil {
		fmt.Fprintln(stderr, err)
		return 1
	}
	b, err := json.Marshal(res)
	if err != nil {
		fmt.Fprintln(stderr, "結果を出力できません:", err)
		return 1
	}
	fmt.Fprintln(stdout, string(b))
	return 0
}
