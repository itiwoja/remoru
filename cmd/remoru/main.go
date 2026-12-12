// Command remoru はホストの本体。使い方は docs/design/03_architecture.md「CLI」。
package main

import (
	"fmt"
	"io"
	"os"

	"github.com/itiwoja/remoru/internal/cli"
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
		case "install", "dump", "export", "verify":
			// 各コマンドは #83 で足す
			fmt.Fprintf(stderr, "remoru host %s は Go 版にまだありません\n", args[1])
			return 1
		}
	}
	fmt.Fprintf(stderr, "知らないコマンドです: %s\n\n%s", args[0], usage)
	return 2
}
