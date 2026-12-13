package install

import (
	"context"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"unicode/utf8"

	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/host/internal/token"
)

// UserStepOptions は実行者側ステップの指定。
type UserStepOptions struct {
	DataDir, ReposRoot string
	// DBPath は DB のパス（データディレクトリの中）
	DBPath string
	// ServiceRunning はサービスが稼働中か。稼働中は DB の設定を書かない
	ServiceRunning bool
	// ReposRootExplicit は --repos-root が指定されたか。稼働中なら DB の config.repos_root と同じときだけ通す
	ReposRootExplicit bool
}

// resolveReal は、存在する部分のシンボリックリンクを（宙に浮いたものも）解決した絶対パス。
// まだ無い部分はそのまま付ける。.. も畳む。
func resolveReal(path string) (string, error) {
	if !filepath.IsAbs(path) {
		return "", errors.New("絶対パスではありません")
	}
	split := func(p string) []string {
		var out []string
		for _, c := range strings.Split(p, "/") {
			if c != "" && c != "." {
				out = append(out, c)
			}
		}
		return out
	}
	pending := split(path)
	resolved := "/"
	hops := 0
	for len(pending) > 0 {
		name := pending[0]
		pending = pending[1:]
		if name == ".." {
			resolved = filepath.Dir(resolved)
			continue
		}
		next := filepath.Join(resolved, name)
		fi, err := os.Lstat(next)
		if err != nil || fi.Mode()&fs.ModeSymlink == 0 {
			resolved = next
			continue
		}
		if hops++; hops > 40 {
			return "", errors.New("シンボリックリンクが深すぎます")
		}
		target, err := os.Readlink(next)
		if err != nil {
			return "", err
		}
		if filepath.IsAbs(target) {
			resolved = "/"
		}
		pending = append(split(target), pending...)
	}
	return resolved, nil
}

// RunUserStep は実行者として、データディレクトリ（0700）・リポジトリ置き場（0755）・DB（0600。
// config.repos_root と config.install_done）・トークン（0600）を整える。2 回目以降も壊さず、
// 既存のトークンは作り直さない。実行者の権限で動くので、リンクをたどっても実行者の権限を超えない。
func RunUserStep(ctx context.Context, o UserStepOptions) (UserStepResult, error) {
	fail := func(path string, err error) error { return fmt.Errorf("%s: %w", path, err) }
	// DB や unit に書く文字列が元のパスと食い違わないよう、UTF-8 でないパスは何もせず断る
	if !utf8.ValidString(o.DataDir) || !utf8.ValidString(o.ReposRoot) {
		return UserStepResult{}, fmt.Errorf("--data-dir と --repos-root は%w", errNotUTF8)
	}

	// 何かを作る・変える前に、リンクを解決した実体で確かめる（~/windows → /mnt/c や
	// repos → data のリンクで、/mnt の禁止や重なりの検査をすり抜けさせない）
	realData, err := resolveReal(o.DataDir)
	if err != nil {
		return UserStepResult{}, fail(o.DataDir, err)
	}
	realRepos, err := resolveReal(o.ReposRoot)
	if err != nil {
		return UserStepResult{}, fail(o.ReposRoot, err)
	}
	for _, c := range []struct{ flag, given, real string }{
		{"--data-dir", o.DataDir, realData}, {"--repos-root", o.ReposRoot, realRepos},
	} {
		if underMnt(c.real) {
			return UserStepResult{}, fmt.Errorf("%s（%s）の実体が /mnt 配下（%s）です。WSL2 の ext4 上を指定してください", c.flag, c.given, c.real)
		}
	}
	if isWithin(realData, realRepos) || isWithin(realRepos, realData) {
		return UserStepResult{}, fmt.Errorf("--data-dir（%s）と --repos-root（%s）の実体が同じ場所か入れ子です（%s と %s）",
			o.DataDir, o.ReposRoot, realData, realRepos)
	}
	// 稼働中の serve が使っている config.repos_root は変えられない。同じ値なら通す（読み取り専用で読める）
	if o.ServiceRunning && o.ReposRootExplicit {
		current, err := currentReposRoot(ctx, o.DBPath)
		if err != nil {
			return UserStepResult{}, fail(o.DBPath, err)
		}
		if current != o.ReposRoot {
			return UserStepResult{}, errors.New("サービスが稼働中のため --repos-root を変えられません（serve が今の設定で動いています）。`sudo systemctl stop remoru` してからやり直してください")
		}
	}

	// リポジトリ置き場を先に作る（ホームに展開した実行ファイル ~/remoru と既定の ~/remoru/repos が
	// ぶつかったときなど、トークンを作る前に止める）
	if err := os.MkdirAll(o.ReposRoot, 0o755); err != nil {
		return UserStepResult{}, mkdirError("--repos-root", o.ReposRoot, err)
	}
	if err := os.Chmod(o.ReposRoot, 0o755); err != nil {
		return UserStepResult{}, err
	}
	// 途中の親は通常の権限で作り、データディレクトリ自体は token が 0700 で作る・直す
	if err := os.MkdirAll(filepath.Dir(o.DataDir), 0o755); err != nil {
		return UserStepResult{}, mkdirError("--data-dir", o.DataDir, err)
	}
	var res UserStepResult
	switch t, err := token.LoadOrCreate(o.DataDir); {
	case errors.Is(err, token.ErrRevoked):
		// 空ファイル（token --revoke 済み）。作り直さず、再発行を案内させる
	case err != nil:
		return UserStepResult{}, err
	default:
		raw := t.Raw()
		res.Token = &raw
	}

	if !o.ServiceRunning {
		st, err := store.Open(ctx, o.DBPath)
		if err != nil {
			return UserStepResult{}, fail(o.DBPath, err)
		}
		err = saveInstallConfig(ctx, st, o.ReposRoot)
		if cerr := st.Close(); err == nil {
			err = cerr
		}
		if err != nil {
			return UserStepResult{}, fail(o.DBPath, err)
		}
		res.ConfigSaved = true
	}
	if _, err := os.Lstat(o.DBPath); err == nil {
		if err := os.Chmod(o.DBPath, 0o600); err != nil {
			return UserStepResult{}, err
		}
	}
	return res, nil
}

// mkdirError は、途中にディレクトリでないファイルがあって作れないときに直し方を添える。
func mkdirError(flag, path string, err error) error {
	var pe *fs.PathError
	if errors.Is(err, syscall.ENOTDIR) && errors.As(err, &pe) {
		return fmt.Errorf("%s を作れません。%s がディレクトリではないファイルです。そのファイルを別の場所へ動かすか、%s で別の場所を指定してください", path, pe.Path, flag)
	}
	return err
}

func saveInstallConfig(ctx context.Context, st *store.Store, reposRoot string) error {
	cfg, err := st.LoadHostConfig(ctx)
	if err != nil {
		return err
	}
	cfg.ReposRoot = &reposRoot
	cfg.InstallDone = true
	return st.SaveHostConfig(ctx, cfg)
}

// currentReposRoot は DB を読み取り専用で開いて config.repos_root を返す。無ければ空。
func currentReposRoot(ctx context.Context, dbPath string) (string, error) {
	if _, err := os.Stat(dbPath); errors.Is(err, fs.ErrNotExist) {
		return "", nil
	}
	st, err := store.OpenReadOnly(ctx, dbPath)
	if err != nil {
		return "", err
	}
	defer st.Close()
	cfg, err := st.LoadHostConfig(ctx)
	if err != nil || cfg.ReposRoot == nil {
		return "", err
	}
	return *cfg.ReposRoot, nil
}
