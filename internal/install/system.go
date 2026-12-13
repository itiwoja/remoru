package install

import (
	"bytes"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
)

// CmdOutput はコマンドの実行結果。
type CmdOutput struct {
	Success        bool
	Stdout, Stderr string
}

// System は外の世界への入口。実物は RealSystem、テストでは偽物を使う。
//
// root で行うのは unit の書き込みと、systemctl・tailscale・schtasks.exe の実行だけ。
// 実行者のパス（データディレクトリ・DB・トークン）に root は触れず、RunAsUser で
// 実行者として動かす（chown は一切しない）。
type System interface {
	// Getenv は環境変数（未設定は空）。
	Getenv(name string) string
	ReadFile(path string) (string, error)
	Exists(path string) bool
	// IsRoot は実効 uid が 0 か。
	IsRoot() bool
	Executable() (string, error)
	// WriteFile は root 所有のファイルを一時ファイル＋ rename で置く（/etc の下だけに使う）。
	WriteFile(path, contents string, mode fs.FileMode) error
	// Run はコマンドを実行する。起動できなかった（無い・権限）ときだけ error。
	Run(name string, args ...string) (CmdOutput, error)
	// RunAsUser は今の実行ファイルを u の権限・ホーム・環境で args を付けて再実行する。
	// 起動の手段（runuser・setpriv・sudo）が 1 つも無ければ error。
	RunAsUser(u User, args ...string) (CmdOutput, error)
}

// RealSystem は実際の OS。
type RealSystem struct{}

// userCommandCandidates は実行者として動かすコマンド列の候補（runuser → setpriv → sudo の順）。
// root の環境変数（HOME・SUDO_*・PATH など）は引き継がず、実行者のものにする。
func userCommandCandidates(u User, exe string, args []string) [][]string {
	env := append([]string{"env", "-i", "HOME=" + u.Home, "USER=" + u.Name, "LOGNAME=" + u.Name,
		"PATH=/usr/local/bin:/usr/bin:/bin", exe}, args...)
	with := func(prefix ...string) []string { return append(prefix, env...) }
	return [][]string{
		with("runuser", "-u", u.Name, "--"),
		with("setpriv", "--reuid="+strconv.Itoa(u.UID), "--regid="+strconv.Itoa(u.GID), "--init-groups"),
		with("sudo", "-u", u.Name, "-H", "--"),
	}
}

func (RealSystem) Getenv(name string) string { return os.Getenv(name) }

func (RealSystem) ReadFile(path string) (string, error) {
	b, err := os.ReadFile(path)
	return string(b), err
}

func (RealSystem) Exists(path string) bool {
	_, err := os.Stat(path)
	return err == nil
}

func (RealSystem) IsRoot() bool { return os.Geteuid() == 0 }

func (RealSystem) Executable() (string, error) { return os.Executable() }

func (RealSystem) WriteFile(path, contents string, mode fs.FileMode) (err error) {
	tmp := filepath.Join(filepath.Dir(path), fmt.Sprintf(".%s.tmp.%d", filepath.Base(path), os.Getpid()))
	os.Remove(tmp)
	defer func() {
		if err != nil {
			os.Remove(tmp)
		}
	}()
	f, err := os.OpenFile(tmp, os.O_WRONLY|os.O_CREATE|os.O_EXCL, mode)
	if err != nil {
		return err
	}
	if _, err := f.WriteString(contents); err != nil {
		f.Close()
		return err
	}
	if err := f.Sync(); err != nil {
		f.Close()
		return err
	}
	if err := f.Close(); err != nil {
		return err
	}
	if err := os.Chmod(tmp, mode); err != nil {
		return err
	}
	return os.Rename(tmp, path)
}

func (RealSystem) Run(name string, args ...string) (CmdOutput, error) {
	cmd := exec.Command(name, args...)
	var out, errb bytes.Buffer
	cmd.Stdout, cmd.Stderr = &out, &errb
	err := cmd.Run()
	var exitErr *exec.ExitError
	if err != nil && !errors.As(err, &exitErr) {
		return CmdOutput{}, err
	}
	return CmdOutput{Success: err == nil, Stdout: out.String(), Stderr: errb.String()}, nil
}

func (s RealSystem) RunAsUser(u User, args ...string) (CmdOutput, error) {
	exe, err := s.Executable()
	if err != nil {
		return CmdOutput{}, err
	}
	last := error(exec.ErrNotFound)
	for _, c := range userCommandCandidates(u, exe, args) {
		out, err := s.Run(c[0], c[1:]...)
		if errors.Is(err, exec.ErrNotFound) {
			last = err
			continue
		}
		return out, err
	}
	return CmdOutput{}, last
}
