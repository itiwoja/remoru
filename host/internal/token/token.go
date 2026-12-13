// Package token はペアリングトークン（docs/design/01_requirements.md「セキュリティ」・03「CLI」）。
//
// トークンはデータディレクトリの token（0600）に置く。失効は空のファイルで表す
// （消すと LoadOrCreate が勝手に作り直すため）。書き込みは一時ファイルを作ってから
// link（新規）か rename（置き換え）で行い、読む側が途中の内容を見ないようにする。
package token

import (
	"crypto/rand"
	"crypto/subtle"
	"encoding/base64"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"syscall"
)

// FileName はデータディレクトリの中のトークンファイルの名前。
const FileName = "token"

// randomBytes はトークンの乱数のバイト数（256 bit）。
const randomBytes = 32

// maxFileSize より大きいトークンファイルは壊れているとみなす。
const maxFileSize = 4096

var (
	// ErrRevoked はトークンが失効している（ファイルが空）。
	ErrRevoked = errors.New("token: トークンは失効済みです。`remoru host token --reissue` で再発行してください")
	// ErrUnsafe はデータディレクトリかトークンファイルの持ち主・種類が正しくない。
	ErrUnsafe = errors.New("token: unsafe data directory or token file")
)

// Token はペアリングトークン。ログに出さないこと。
type Token string

// String は伏せ字を返す（%v でうっかり出さないため）。値は Raw で取る。
func (t Token) String() string { return "Token(****)" }

// Raw はトークンの文字列を返す（ファイル保存と CLI の表示だけに使う）。
func (t Token) Raw() string { return string(t) }

// Verify は候補と定数時間で比べる。
func (t Token) Verify(candidate string) bool {
	return t != "" && subtle.ConstantTimeCompare([]byte(t), []byte(candidate)) == 1
}

// Generate は 32 バイトの暗号論的乱数から BASE64URL（パディングなし）のトークンを作る。
func Generate() (Token, error) {
	b := make([]byte, randomBytes)
	if _, err := rand.Read(b); err != nil {
		return "", err
	}
	return Token(base64.RawURLEncoding.EncodeToString(b)), nil
}

// Source は conn.hello ごとに候補を照合するもの。
type Source interface {
	Verify(candidate string) bool
}

// FileSource は照合のたびにトークンファイルを読み直す。稼働中の serve にも
// `token --reissue` / `--revoke` がすぐ効く。読めない・失効済みならすべて拒否する。
type FileSource struct{ DataDir string }

// Verify はファイルを読み直して照合する。
func (s FileSource) Verify(candidate string) bool {
	t, err := Load(s.DataDir)
	return err == nil && t.Verify(candidate)
}

// openDataDir はデータディレクトリを（無ければ 0700 で作って）開き、持ち主と権限を確かめる。
// 持ち主が自分でなければ ErrUnsafe。権限が 0700 でなければ直す。
func openDataDir(dir string, create bool) (*os.Root, error) {
	if create {
		if err := os.MkdirAll(dir, 0o700); err != nil {
			return nil, err
		}
	}
	fi, err := os.Lstat(dir)
	if err != nil {
		return nil, err
	}
	if !fi.IsDir() {
		return nil, fmt.Errorf("%w: %s はディレクトリではありません", ErrUnsafe, dir)
	}
	if err := checkOwner(fi, dir); err != nil {
		return nil, err
	}
	if fi.Mode().Perm() != 0o700 {
		if err := os.Chmod(dir, 0o700); err != nil {
			return nil, err
		}
	}
	return os.OpenRoot(dir)
}

func checkOwner(fi fs.FileInfo, name string) error {
	st, ok := fi.Sys().(*syscall.Stat_t)
	if !ok {
		return nil
	}
	if int(st.Uid) != os.Getuid() {
		return fmt.Errorf("%w: %s の持ち主が実行ユーザーではありません", ErrUnsafe, name)
	}
	return nil
}

// readFile はトークンファイルを開いて確かめ（通常のファイル・持ち主・0600）、中身を読む。
func readFile(root *os.Root) (Token, error) {
	fi, err := root.Lstat(FileName)
	if err != nil {
		return "", err
	}
	if !fi.Mode().IsRegular() {
		return "", fmt.Errorf("%w: token が通常のファイルではありません", ErrUnsafe)
	}
	f, err := root.OpenFile(FileName, os.O_RDONLY|syscall.O_NOFOLLOW, 0)
	if err != nil {
		return "", err
	}
	defer f.Close()
	fi, err = f.Stat()
	if err != nil {
		return "", err
	}
	if err := checkOwner(fi, FileName); err != nil {
		return "", err
	}
	if fi.Mode().Perm() != 0o600 {
		if err := f.Chmod(0o600); err != nil {
			return "", err
		}
	}
	b, err := io.ReadAll(io.LimitReader(f, maxFileSize+1))
	if err != nil {
		return "", err
	}
	if len(b) > maxFileSize {
		return "", fmt.Errorf("%w: token が大きすぎます", ErrUnsafe)
	}
	t := strings.TrimSpace(string(b))
	if t == "" {
		return "", ErrRevoked
	}
	return Token(t), nil
}

// Load はトークンを読む。無ければ fs.ErrNotExist、空なら ErrRevoked。
func Load(dataDir string) (Token, error) {
	root, err := openDataDir(dataDir, false)
	if err != nil {
		return "", err
	}
	defer root.Close()
	return readFile(root)
}

// LoadOrCreate はトークンを読み、無ければ作って 0600 で置く。失効済みなら ErrRevoked。
func LoadOrCreate(dataDir string) (Token, error) {
	root, err := openDataDir(dataDir, true)
	if err != nil {
		return "", err
	}
	defer root.Close()
	t, err := readFile(root)
	if !errors.Is(err, fs.ErrNotExist) {
		return t, err
	}
	t, err = Generate()
	if err != nil {
		return "", err
	}
	tmp, err := writeTemp(root, t.Raw())
	if err != nil {
		return "", err
	}
	defer root.Remove(tmp)
	if err := root.Link(tmp, FileName); err != nil {
		if errors.Is(err, fs.ErrExist) {
			// ほかのプロセスが先に作った
			return readFile(root)
		}
		return "", err
	}
	return t, nil
}

// Replace はトークンを新しい値に置き換える（`token --reissue`）。
func Replace(dataDir string, t Token) error { return replace(dataDir, t.Raw()) }

// Revoke はトークンファイルを空にして、以降の接続をすべて拒否させる（`token --revoke`）。
func Revoke(dataDir string) error { return replace(dataDir, "") }

func replace(dataDir, contents string) error {
	root, err := openDataDir(dataDir, true)
	if err != nil {
		return err
	}
	defer root.Close()
	if fi, err := root.Lstat(FileName); err == nil && !fi.Mode().IsRegular() {
		return fmt.Errorf("%w: token が通常のファイルではありません", ErrUnsafe)
	}
	tmp, err := writeTemp(root, contents)
	if err != nil {
		return err
	}
	if err := root.Rename(tmp, FileName); err != nil {
		root.Remove(tmp)
		return err
	}
	return nil
}

// writeTemp はデータディレクトリの中に 0600 の一時ファイルを作って書き、名前を返す。
func writeTemp(root *os.Root, contents string) (string, error) {
	for range 16 {
		b := make([]byte, 8)
		if _, err := rand.Read(b); err != nil {
			return "", err
		}
		name := ".token." + base64.RawURLEncoding.EncodeToString(b) + ".tmp"
		f, err := root.OpenFile(name, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
		if errors.Is(err, fs.ErrExist) {
			continue
		}
		if err != nil {
			return "", err
		}
		_, werr := f.WriteString(contents)
		serr := f.Sync()
		cerr := f.Close()
		if err := errors.Join(werr, serr, cerr); err != nil {
			root.Remove(name)
			return "", err
		}
		return name, nil
	}
	return "", errors.New("token: could not create a temporary file")
}

// Path はトークンファイルのパス。
func Path(dataDir string) string { return filepath.Join(dataDir, FileName) }
