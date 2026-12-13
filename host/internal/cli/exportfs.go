package cli

import (
	"errors"
	"fmt"
	"os"
	"strings"
	"sync/atomic"
	"syscall"

	"github.com/itiwoja/remoru/host/internal/store"
)

// exportRoot は export の出力先。ルートを開いたディレクトリ FD から 1 段ずつ
// O_NOFOLLOW | O_DIRECTORY で開くので、確かめてから作るまでの間にパスをリンクへ
// 差し替えられても、出力先の外へは書かない。
type exportRoot struct{ fd int }

// openExportRoot は出力先を（無ければ作って）開く。ルートは利用者が指定したパスなのでリンクをたどってよい。
func openExportRoot(path string) (*exportRoot, error) {
	if err := os.MkdirAll(path, 0o755); err != nil {
		return nil, err
	}
	fd, err := syscall.Open(path, syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_CLOEXEC, 0)
	if err != nil {
		return nil, &os.PathError{Op: "open", Path: path, Err: err}
	}
	return &exportRoot{fd: fd}, nil
}

func (r *exportRoot) Close() error { return syscall.Close(r.fd) }

var errBadExportPath = errors.New("出力先が不正です")

var tmpCounter atomic.Uint64

// Create は rel（ルートからの相対パス）の同じディレクトリに新しい一時ファイルを作る。
// Commit で rel へ置き換えるので、既にあるファイル（別名やハードリンクを含む）を切り詰めない。
// 途中のディレクトリは作る。途中にシンボリックリンクがあれば失敗する。
func (r *exportRoot) Create(rel string) (store.ExportFile, error) {
	names := strings.Split(rel, "/")
	for _, n := range names {
		if n == "" || n == "." || n == ".." {
			return nil, errBadExportPath
		}
	}
	dir, err := syscall.Dup(r.fd)
	if err != nil {
		return nil, err
	}
	syscall.CloseOnExec(dir)
	for _, name := range names[:len(names)-1] {
		next, err := openDirNoFollow(dir, name)
		syscall.Close(dir)
		if err != nil {
			return nil, err
		}
		dir = next
	}
	tmp := fmt.Sprintf(".remoru-tmp.%d.%d", os.Getpid(), tmpCounter.Add(1))
	fd, err := syscall.Openat(dir, tmp, syscall.O_WRONLY|syscall.O_CREAT|syscall.O_EXCL|syscall.O_NOFOLLOW|syscall.O_CLOEXEC, 0o644)
	if err != nil {
		syscall.Close(dir)
		return nil, err
	}
	return &exportFile{f: os.NewFile(uintptr(fd), tmp), dir: dir, tmp: tmp, name: names[len(names)-1]}, nil
}

func openDirNoFollow(parent int, name string) (int, error) {
	const flags = syscall.O_RDONLY | syscall.O_DIRECTORY | syscall.O_NOFOLLOW | syscall.O_CLOEXEC
	fd, err := syscall.Openat(parent, name, flags, 0)
	if errors.Is(err, syscall.ENOENT) {
		if err := syscall.Mkdirat(parent, name, 0o755); err != nil && !errors.Is(err, syscall.EEXIST) {
			return -1, err
		}
		fd, err = syscall.Openat(parent, name, flags, 0)
	}
	if errors.Is(err, syscall.ELOOP) || errors.Is(err, syscall.ENOTDIR) {
		return -1, fmt.Errorf("%s: ディレクトリではないか、シンボリックリンクです", name)
	}
	return fd, err
}

// exportFile は書き込み中の一時ファイル。Commit するまでは出力先に現れない。
type exportFile struct {
	f         *os.File
	dir       int
	tmp, name string
}

func (e *exportFile) Write(p []byte) (int, error) { return e.f.Write(p) }

func (e *exportFile) Commit() error {
	defer syscall.Close(e.dir)
	if err := e.f.Close(); err != nil {
		syscall.Unlinkat(e.dir, e.tmp)
		return err
	}
	if err := syscall.Renameat(e.dir, e.tmp, e.dir, e.name); err != nil {
		syscall.Unlinkat(e.dir, e.tmp)
		return err
	}
	return nil
}

func (e *exportFile) Abort() {
	e.f.Close()
	syscall.Unlinkat(e.dir, e.tmp)
	syscall.Close(e.dir)
}
