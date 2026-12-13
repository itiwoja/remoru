package cli

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"time"

	"github.com/itiwoja/remoru/host/internal/store"
)

// dump / export / verify は DB を読み取り専用で直接開く（03「CLI」）。serve の稼働中でも使える。

func openForMaintenance(ctx context.Context, env Env, stderr io.Writer) (*store.Store, bool) {
	dir, err := env.DataDir()
	if err != nil {
		fmt.Fprintln(stderr, err)
		return nil, false
	}
	path := filepath.Join(dir, DBFileName)
	if _, err := os.Stat(path); errors.Is(err, fs.ErrNotExist) {
		fmt.Fprintf(stderr, "DB がありません: %s（REMORU_DATA_DIR を確かめてください）\n", path)
		return nil, false
	}
	st, err := store.OpenReadOnly(ctx, path)
	if err != nil {
		fmt.Fprintf(stderr, "DB を開けません: %s: %v\n", path, err)
		return nil, false
	}
	return st, true
}

func parseNoArgs(flags *flag.FlagSet, args []string, stderr io.Writer) bool {
	if err := flags.Parse(args); err != nil {
		return false
	}
	if flags.NArg() > 0 {
		fmt.Fprintf(stderr, "余分な引数があります: %v\n", flags.Args())
		return false
	}
	return true
}

// Dump は `remoru host dump [--out FILE]`：VACUUM INTO で DB の一貫した写しを書く。
// 出力先がすでにあれば（DB 自身やリンクも）断る。
func Dump(args []string, env Env, now func() time.Time, stdout, stderr io.Writer) int {
	flags := flag.NewFlagSet("remoru host dump", flag.ContinueOnError)
	flags.SetOutput(stderr)
	out := flags.String("out", "", "書き出すファイル（既定は ./remoru-<日時>.db）")
	if !parseNoArgs(flags, args, stderr) {
		return 2
	}
	if *out == "" {
		*out = "remoru-" + now().Format("20060102-150405") + ".db"
	}
	ctx := context.Background()
	st, ok := openForMaintenance(ctx, env, stderr)
	if !ok {
		return 1
	}
	defer st.Close()
	// 先に空のファイルを作る。O_EXCL なので、既にあるファイルやリンク（宙に浮いたものも）には書かない
	f, err := os.OpenFile(*out, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		if errors.Is(err, fs.ErrExist) {
			fmt.Fprintf(stderr, "出力先がすでにあります: %s\n", *out)
		} else {
			fmt.Fprintln(stderr, "出力先を作れません:", err)
		}
		return 1
	}
	f.Close()
	if err := st.VacuumInto(ctx, *out); err != nil {
		os.Remove(*out)
		fmt.Fprintln(stderr, "DB の写しを書けません:", err)
		return 1
	}
	fmt.Fprintln(stdout, *out)
	fmt.Fprintln(stderr, "DB の写しを書きました。戻すときはサービスを止めて remoru.db を置き換え、-wal・-shm を消してください。")
	return 0
}

// Export は `remoru host export [--out DIR]`：スレッドごとに DIR/<リポジトリ名>/<ブランチ>.md を書く。
func Export(args []string, env Env, stdout, stderr io.Writer) int {
	flags := flag.NewFlagSet("remoru host export", flag.ContinueOnError)
	flags.SetOutput(stderr)
	out := flags.String("out", "remoru-export", "書き出すディレクトリ")
	if !parseNoArgs(flags, args, stderr) {
		return 2
	}
	ctx := context.Background()
	st, ok := openForMaintenance(ctx, env, stderr)
	if !ok {
		return 1
	}
	defer st.Close()
	root, err := openExportRoot(*out)
	if err != nil {
		fmt.Fprintln(stderr, "出力先を開けません:", err)
		return 1
	}
	defer root.Close()
	n, err := st.Export(ctx, root.Create)
	if err != nil {
		fmt.Fprintln(stderr, "書き出しに失敗しました:", err)
		return 1
	}
	fmt.Fprintln(stdout, *out)
	fmt.Fprintf(stderr, "%d 件のスレッドを書き出しました。\n", n)
	return 0
}

// Verify は `remoru host verify`：問題を 1 件 1 行で出し、問題があれば終了コード 1。
func Verify(args []string, env Env, stdout, stderr io.Writer) int {
	flags := flag.NewFlagSet("remoru host verify", flag.ContinueOnError)
	flags.SetOutput(stderr)
	if !parseNoArgs(flags, args, stderr) {
		return 2
	}
	ctx := context.Background()
	st, ok := openForMaintenance(ctx, env, stderr)
	if !ok {
		return 1
	}
	defer st.Close()
	problems, err := st.Verify(ctx)
	if err != nil {
		fmt.Fprintln(stderr, "調べられません:", err)
		return 1
	}
	for _, p := range problems {
		fmt.Fprintln(stdout, p)
	}
	if len(problems) > 0 {
		fmt.Fprintf(stderr, "%d 件の問題が見つかりました。\n", len(problems))
		return 1
	}
	fmt.Fprintln(stderr, "問題は見つかりませんでした。")
	return 0
}
