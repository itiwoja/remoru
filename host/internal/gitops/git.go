package gitops

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"time"
)

// maxGitOutput は git の stdout・stderr をそれぞれ持っておく上限。超えた分は読み捨てる。
const maxGitOutput = 8 << 20

// errTimeout は git が期限までに終わらなかった。
var errTimeout = errors.New("timeout")

// gitCommand はプロセスグループを分けた git を作る。期限が来たらグループごと SIGKILL し、
// 本体が終わったあとも子孫がパイプを持ち続けるときは 2 秒で読み取りを打ち切る。
// git の認証はホストのユーザーのもの（~/.ssh・gh など）をそのまま使う。
func gitCommand(ctx context.Context, gitBin string, args ...string) *exec.Cmd {
	cmd := exec.CommandContext(ctx, gitBin, args...)
	cmd.Stdin = nil
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	cmd.Cancel = func() error { return killGroup(cmd.Process, syscall.SIGKILL) }
	cmd.WaitDelay = 2 * time.Second
	return cmd
}

// killGroup はプロセスグループへシグナルを送る。グループがもう無ければ何もしない。
func killGroup(p *os.Process, sig syscall.Signal) error {
	if p == nil || p.Pid <= 0 || p.Pid == syscall.Getpgrp() {
		return nil
	}
	if err := syscall.Kill(-p.Pid, sig); err != nil && !errors.Is(err, syscall.ESRCH) {
		return err
	}
	return nil
}

// cappedBuffer は上限を超えた分を捨てる io.Writer。
type cappedBuffer struct {
	buf bytes.Buffer
	max int
}

func (c *cappedBuffer) Write(p []byte) (int, error) {
	if room := c.max - c.buf.Len(); room > 0 {
		c.buf.Write(p[:min(len(p), room)])
	}
	return len(p), nil
}

type gitResult struct {
	stdout, stderr []byte
	exitCode       int
}

// runGit は git を動かして出力を集める。起動・待機の失敗と期限切れは error、終了コードは exitCode。
func runGit(ctx context.Context, gitBin, dir string, args ...string) (gitResult, error) {
	full := append([]string{"-C", dir}, args...)
	cmd := gitCommand(ctx, gitBin, full...)
	out := &cappedBuffer{max: maxGitOutput}
	errOut := &cappedBuffer{max: maxGitOutput}
	cmd.Stdout, cmd.Stderr = out, errOut
	err := cmd.Run()
	res := gitResult{stdout: out.buf.Bytes(), stderr: errOut.buf.Bytes()}
	if ctx.Err() != nil {
		return res, errTimeout
	}
	var exitErr *exec.ExitError
	if errors.As(err, &exitErr) {
		res.exitCode = exitErr.ExitCode()
		return res, nil
	}
	return res, err
}

// gitStdout は成功したときの stdout（前後の空白を除く）を返す。
func gitStdout(ctx context.Context, gitBin, dir string, args ...string) (string, bool) {
	r, err := runGit(ctx, gitBin, dir, args...)
	if err != nil || r.exitCode != 0 {
		return "", false
	}
	return strings.TrimSpace(string(r.stdout)), true
}

// detectDefaultBranch は origin/HEAD の指すブランチ、無ければ今の HEAD のブランチを返す。取れなければ空。
func detectDefaultBranch(ctx context.Context, gitBin, repoPath string, timeout time.Duration) string {
	if fi, err := os.Stat(repoPath); err != nil || !fi.IsDir() {
		return ""
	}
	ctx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	if s, ok := gitStdout(ctx, gitBin, repoPath, "symbolic-ref", "--short", "refs/remotes/origin/HEAD"); ok {
		if b := strings.TrimPrefix(s, "origin/"); b != "" {
			return b
		}
	}
	if s, ok := gitStdout(ctx, gitBin, repoPath, "symbolic-ref", "--short", "HEAD"); ok && s != "" {
		return s
	}
	return ""
}

func refExists(ctx context.Context, gitBin, repoPath, ref string) (bool, error) {
	r, err := runGit(ctx, gitBin, repoPath, "show-ref", "--verify", "--quiet", "--", ref)
	if err != nil {
		return false, err
	}
	return r.exitCode == 0, nil
}

// worktreeError はワークツリーの作成の失敗。invalid なら INVALID_PARAM、そうでなければ INTERNAL。
type worktreeError struct {
	invalid bool
	msg     string
}

func (e *worktreeError) Error() string { return e.msg }

// addWorktree は wtPath にワークツリーを作る。ブランチがローカルにあればそれを、無ければ
// baseBranch（ローカル → origin）か origin/<branch> か HEAD から新しく作る。
func addWorktree(ctx context.Context, gitBin, mainPath, wtPath, branch, baseBranch string, timeout time.Duration) error {
	ctx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	execErr := func(err error) error {
		if errors.Is(err, errTimeout) {
			return &worktreeError{msg: "git worktree add がタイムアウトしました"}
		}
		return &worktreeError{msg: "git worktree add の実行に失敗しました: " + err.Error()}
	}
	local, err := refExists(ctx, gitBin, mainPath, "refs/heads/"+branch)
	if err != nil {
		return execErr(err)
	}
	var args []string
	if local {
		args = []string{"worktree", "add", "--", wtPath, branch}
	} else {
		var start string
		if baseBranch != "" {
			for _, ref := range []string{"refs/heads/" + baseBranch, "refs/remotes/origin/" + baseBranch} {
				ok, err := refExists(ctx, gitBin, mainPath, ref)
				if err != nil {
					return execErr(err)
				}
				if ok {
					start = ref
					break
				}
			}
			if start == "" {
				return &worktreeError{invalid: true, msg: "基点ブランチが見つかりません: " + baseBranch}
			}
		} else {
			ok, err := refExists(ctx, gitBin, mainPath, "refs/remotes/origin/"+branch)
			if err != nil {
				return execErr(err)
			}
			start = "HEAD"
			if ok {
				start = "refs/remotes/origin/" + branch
			}
		}
		args = []string{"worktree", "add", "-b", branch, "--", wtPath, start}
	}
	r, err := runGit(ctx, gitBin, mainPath, args...)
	if err != nil {
		return execErr(err)
	}
	if r.exitCode != 0 {
		stderr := strings.TrimSpace(string(r.stderr))
		if stderr == "" {
			return &worktreeError{invalid: true, msg: "git worktree add に失敗しました"}
		}
		return &worktreeError{invalid: true, msg: "ワークツリーの作成に失敗しました: " + stderr}
	}
	return nil
}

// removeWorktree は git worktree remove --force → ディレクトリの削除 → git worktree prune の順に片付ける。
func removeWorktree(ctx context.Context, gitBin, mainPath, wtPath string, timeout time.Duration) error {
	ctx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	var gitErr string
	r, err := runGit(ctx, gitBin, mainPath, "worktree", "remove", "--force", "--", wtPath)
	switch {
	case errors.Is(err, errTimeout):
		return errors.New("git worktree remove がタイムアウトしました")
	case err != nil:
		gitErr = "git worktree remove の実行に失敗しました: " + err.Error()
	case r.exitCode != 0:
		gitErr = strings.TrimSpace(string(r.stderr))
		if gitErr == "" {
			gitErr = "git worktree remove に失敗しました"
		}
	}
	if err := removePath(wtPath); err != nil {
		if gitErr != "" {
			return fmt.Errorf("ワークツリーディレクトリの削除に失敗しました: %v (%s)", err, gitErr)
		}
		return fmt.Errorf("ワークツリーディレクトリの削除に失敗しました: %v", err)
	}
	if _, err := runGit(ctx, gitBin, mainPath, "worktree", "prune"); err != nil {
		// 片付けの続きなので失敗しても続ける
		_ = err
	}
	return nil
}

// removePath はディレクトリかファイルを消す。無ければ何もしない。シンボリックリンクはたどらない。
func removePath(p string) error {
	fi, err := os.Lstat(p)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	if fi.IsDir() {
		err = os.RemoveAll(p)
	} else {
		err = os.Remove(p)
	}
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	return err
}

var _ io.Writer = (*cappedBuffer)(nil)

// gitWorktree は `git worktree list --porcelain` の 1 件。
type gitWorktree struct {
	Path     string // EvalSymlinks + Clean 後の実パス
	RawPath  string // git が出した元のパス
	Branch   string // refs/heads/ を除いたブランチ名（detached のときは短縮 HEAD）
	Head     string
	Detached bool
	Bare     bool
	Prunable bool
}

func canonicalPath(p string) string {
	if p == "" {
		return ""
	}
	if real, err := filepath.EvalSymlinks(p); err == nil {
		p = real
	}
	return filepath.Clean(p)
}

// parseWorktreeListPorcelain は `git worktree list --porcelain` の出力を 1 件ずつに分ける。
func parseWorktreeListPorcelain(out string) []gitWorktree {
	var wts []gitWorktree
	var cur *gitWorktree
	flush := func() {
		if cur == nil || cur.RawPath == "" {
			cur = nil
			return
		}
		cur.Path = canonicalPath(cur.RawPath)
		if cur.Branch == "" && cur.Detached && cur.Head != "" {
			cur.Branch = cur.Head[:min(7, len(cur.Head))]
		}
		wts = append(wts, *cur)
		cur = nil
	}
	for _, rawLine := range strings.Split(out, "\n") {
		line := strings.TrimRight(rawLine, "\r")
		if line == "" {
			flush()
			continue
		}
		if p, ok := strings.CutPrefix(line, "worktree "); ok {
			flush()
			cur = &gitWorktree{RawPath: p}
			continue
		}
		if cur == nil {
			continue
		}
		switch {
		case strings.HasPrefix(line, "HEAD "):
			cur.Head = strings.TrimPrefix(line, "HEAD ")
		case strings.HasPrefix(line, "branch "):
			ref := strings.TrimPrefix(line, "branch ")
			cur.Branch = strings.TrimPrefix(ref, "refs/heads/")
		case line == "detached":
			cur.Detached = true
		case line == "bare":
			cur.Bare = true
		case line == "prunable" || strings.HasPrefix(line, "prunable "):
			cur.Prunable = true
		}
	}
	flush()
	return wts
}

// listWorktrees は `git worktree list --porcelain` の一覧を返す。取れなければ ok=false。
func listWorktrees(ctx context.Context, gitBin, repoPath string, timeout time.Duration) ([]gitWorktree, bool) {
	if fi, err := os.Stat(repoPath); err != nil || !fi.IsDir() {
		return nil, false
	}
	ctx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	r, err := runGit(ctx, gitBin, repoPath, "worktree", "list", "--porcelain")
	if err != nil || r.exitCode != 0 {
		return nil, false
	}
	return parseWorktreeListPorcelain(string(r.stdout)), true
}

// worktreeGone はワークツリーのディレクトリが無い、または git が知らないとき true。
// ディレクトリの状態が ENOENT 以外で読めないときは、消さないよう false にする。
func worktreeGone(path string, live map[string]bool) bool {
	real, err := filepath.EvalSymlinks(path)
	if err != nil {
		return errors.Is(err, os.ErrNotExist)
	}
	return !live[filepath.Clean(real)]
}
