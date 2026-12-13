package cli

import (
	"errors"
	"flag"
	"fmt"
	"io"

	"github.com/itiwoja/remoru/host/internal/token"
)

// Token は `remoru host token [--show|--reissue|--revoke|--link]`。どれも無ければ --show。
func Token(args []string, env Env, stdout, stderr io.Writer) int {
	fs := flag.NewFlagSet("remoru host token", flag.ContinueOnError)
	fs.SetOutput(stderr)
	show := fs.Bool("show", false, "トークンを出す")
	reissue := fs.Bool("reissue", false, "新しいトークンを発行する（前のトークンは使えなくなる）")
	revoke := fs.Bool("revoke", false, "トークンを失効させる（以降の接続をすべて断る）")
	link := fs.Bool("link", false, "トークン付きの Web リンクを出す")
	if err := fs.Parse(args); err != nil {
		return 2
	}
	if fs.NArg() > 0 {
		fmt.Fprintf(stderr, "余分な引数があります: %v\n", fs.Args())
		return 2
	}
	n := 0
	for _, b := range []bool{*show, *reissue, *revoke, *link} {
		if b {
			n++
		}
	}
	if n > 1 {
		fmt.Fprintln(stderr, "--show / --reissue / --revoke / --link はどれか1つだけ指定してください")
		return 2
	}
	dir, err := env.DataDir()
	if err != nil {
		fmt.Fprintln(stderr, err)
		return 1
	}
	switch {
	case *reissue:
		t, err := token.Generate()
		if err == nil {
			err = token.Replace(dir, t)
		}
		if err != nil {
			fmt.Fprintln(stderr, "トークンを発行できません:", err)
			return 1
		}
		fmt.Fprintln(stdout, t.Raw())
		fmt.Fprintln(stderr, "新しいトークンを発行しました。以前のトークンはもう使えません。")
	case *revoke:
		if err := token.Revoke(dir); err != nil {
			fmt.Fprintln(stderr, "トークンを失効させられません:", err)
			return 1
		}
		fmt.Fprintln(stderr, "トークンを失効させました。以降の接続はすべて拒否されます。復帰は `remoru host token --reissue` です。")
	case *link:
		t, ok := loadForCLI(dir, stderr)
		if !ok {
			return 1
		}
		port, err := env.Port()
		if err != nil {
			fmt.Fprintln(stderr, err)
			return 1
		}
		origin := localOrigin(port)
		if origins, ok := servedOrigins(port); len(origins) > 0 {
			origin = origins[0]
		} else if ok {
			fmt.Fprintf(stderr, "tailscale serve でポート %d を公開していないため、このホストでしか開けないリンクを出します。ほかの端末から使うには `sudo remoru host install` で公開してください。\n", port)
		}
		fmt.Fprintln(stdout, tokenLink(origin, t.Raw()))
		fmt.Fprintln(stderr, "このリンクにはトークンが含まれます。人に送らないでください。")
	default:
		t, ok := loadForCLI(dir, stderr)
		if !ok {
			return 1
		}
		fmt.Fprintln(stdout, t.Raw())
	}
	return 0
}

func loadForCLI(dir string, stderr io.Writer) (token.Token, bool) {
	t, err := token.LoadOrCreate(dir)
	if errors.Is(err, token.ErrRevoked) {
		fmt.Fprintln(stderr, "トークンは失効済みです。`remoru host token --reissue` で再発行してください。")
		return "", false
	}
	if err != nil {
		fmt.Fprintln(stderr, "トークンを読めません:", err)
		return "", false
	}
	return t, true
}
