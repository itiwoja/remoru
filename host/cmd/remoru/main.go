// Command remoru はホストの本体。使い方は docs/design/03_architecture.md「CLI」。
package main

import (
	"fmt"
	"io"
	"os"
	"time"

	"github.com/itiwoja/remoru/host/internal/cli"
	"github.com/itiwoja/remoru/host/internal/install"
)

// version はリリースのビルドで -ldflags "-X main.version=…" で入れる。
var version = "0.0.0-dev"

const usage = `使い方:
  remoru host <コマンド>   ホストを動かす（install / serve / token / dump / export / verify）
  remoru --version         版を出す
`

func main() {
	os.Exit(run(os.Args[1:], os.Stdout, os.Stderr))
}

func run(args []string, stdout, stderr io.Writer) int {
	if len(args) == 0 {
		fmt.Fprint(stderr, usage)
		return 2
	}
	switch args[0] {
	case "--version", "-V":
		fmt.Fprintln(stdout, "remoru", version)
		return 0
	case "-h", "--help", "help":
		fmt.Fprint(stdout, usage)
		return 0
	case "host":
		if len(args) < 2 {
			fmt.Fprint(stderr, usage)
			return 2
		}
		switch args[1] {
		case "serve":
			return cli.Serve(args[2:], cli.OSEnv, version, stderr)
		case "token":
			return cli.Token(args[2:], cli.OSEnv, stdout, stderr)
		case "dump":
			return cli.Dump(args[2:], cli.OSEnv, time.Now, stdout, stderr)
		case "export":
			return cli.Export(args[2:], cli.OSEnv, stdout, stderr)
		case "verify":
			return cli.Verify(args[2:], cli.OSEnv, stdout, stderr)
		case "install":
			return cli.Install(args[2:], install.RealSystem{}, stdout, stderr)
		case install.UserStepCommand: // install が実行者の権限で呼ぶ隠しサブコマンド
			return cli.InstallUserStep(args[2:], stdout, stderr)
		}
	}
	fmt.Fprintf(stderr, "知らないコマンドです: %s\n\n%s", args[0], usage)
	return 2
}
