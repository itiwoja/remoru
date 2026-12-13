package harness

import (
	"bufio"
	"bytes"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"
	"unicode/utf8"
)

// AbortGrace は中断で SIGTERM を送ってから SIGKILL までの猶予（03「ハーネスの中断」）。テストで短くする。
var AbortGrace = 5 * time.Second

const (
	groupPollInterval = 25 * time.Millisecond
	sigkillReapWait   = 500 * time.Millisecond
	// エラーに添える stderr の末尾の上限
	maxStderrTail = 8 * 1024
)

// ResolveBinary はコマンド名を PATH から探す。見つからなければ KindCLINotFound。
func ResolveBinary(command string) (string, error) {
	p, err := exec.LookPath(command)
	if err != nil {
		return "", &Error{Kind: KindCLINotFound, Msg: command}
	}
	return p, nil
}

// Proc は自分のプロセスグループで動かす子プロセス。
type Proc struct {
	cmd  *exec.Cmd
	pgid int
	// 親側の端。使わないものは nil
	Stdin  *os.File
	Stdout *os.File
	Stderr *os.File

	waited chan struct{}
	state  *os.ProcessState
}

// Pipes は Start でつなぐ標準入出力。
type Pipes struct{ Stdin, Stdout, Stderr bool }

// Start は cmd を新しいプロセスグループのリーダーとして起動する。
//
// パイプは os.Pipe で作るので、cmd.Wait はパイプの読み終わりを待たない
// （子孫がパイプを持ち続けても、リーダーの終了は分かる）。
func Start(cmd *exec.Cmd, p Pipes) (*Proc, error) {
	if cmd.SysProcAttr == nil {
		cmd.SysProcAttr = &syscall.SysProcAttr{}
	}
	if !cmd.SysProcAttr.Setsid {
		cmd.SysProcAttr.Setpgid = true
	}
	pr := &Proc{cmd: cmd, waited: make(chan struct{})}
	var childEnds []*os.File
	closeAll := func(fs ...*os.File) {
		for _, f := range fs {
			if f != nil {
				f.Close()
			}
		}
	}
	pipe := func(parentReads bool) (*os.File, error) {
		r, w, err := os.Pipe()
		if err != nil {
			return nil, err
		}
		if parentReads {
			childEnds = append(childEnds, w)
			return r, nil
		}
		childEnds = append(childEnds, r)
		return w, nil
	}
	var err error
	if p.Stdin {
		if pr.Stdin, err = pipe(false); err != nil {
			return nil, &Error{Kind: KindSpawn, Err: err}
		}
		cmd.Stdin = childEnds[len(childEnds)-1]
	}
	if p.Stdout {
		if pr.Stdout, err = pipe(true); err != nil {
			closeAll(pr.Stdin)
			closeAll(childEnds...)
			return nil, &Error{Kind: KindSpawn, Err: err}
		}
		cmd.Stdout = childEnds[len(childEnds)-1]
	}
	if p.Stderr {
		if pr.Stderr, err = pipe(true); err != nil {
			closeAll(pr.Stdin, pr.Stdout)
			closeAll(childEnds...)
			return nil, &Error{Kind: KindSpawn, Err: err}
		}
		cmd.Stderr = childEnds[len(childEnds)-1]
	}
	err = cmd.Start()
	closeAll(childEnds...)
	if err != nil {
		closeAll(pr.Stdin, pr.Stdout, pr.Stderr)
		return nil, &Error{Kind: KindSpawn, Err: err}
	}
	pr.pgid = cmd.Process.Pid
	go func() {
		_ = cmd.Wait()
		pr.state = cmd.ProcessState
		close(pr.waited)
	}()
	return pr, nil
}

// Pgid はプロセスグループ ID。
func (p *Proc) Pgid() int { return p.pgid }

// Exited はリーダーが終わったら閉じる。
func (p *Proc) Exited() <-chan struct{} { return p.waited }

// State はリーダーの終了状態。終わる前は nil。
func (p *Proc) State() *os.ProcessState {
	select {
	case <-p.waited:
		return p.state
	default:
		return nil
	}
}

// Success はリーダーが終了コード 0 で終わったか。
func (p *Proc) Success() bool {
	s := p.State()
	return s != nil && s.Success()
}

// StatusText はエラー文に添える終了状態。
func (p *Proc) StatusText() string {
	s := p.State()
	if s == nil {
		return "終了状態不明"
	}
	if ws, ok := s.Sys().(syscall.WaitStatus); ok && ws.Signaled() {
		return "シグナル " + ws.Signal().String()
	}
	return "終了コード " + strconv.Itoa(s.ExitCode())
}

// Terminate はプロセスグループ全体に SIGTERM を送り、grace のうちに終わらなければ SIGKILL を送る。
// リーダーが先に終わっていても、グループに子孫が残っていれば止める。
func (p *Proc) Terminate(grace time.Duration) {
	exited := p.State() != nil
	if exited && !GroupAlive(p.pgid) {
		return
	}
	signalGroup(p.pgid, syscall.SIGTERM)
	deadline := time.Now().Add(grace)
	if !exited {
		t := time.NewTimer(grace)
		select {
		case <-p.waited:
			exited = true
		case <-t.C:
		}
		t.Stop()
	}
	if exited && waitGroupExit(p.pgid, deadline) {
		return
	}
	signalGroup(p.pgid, syscall.SIGKILL)
	<-p.waited
	if !waitGroupExit(p.pgid, time.Now().Add(sigkillReapWait)) {
		signalGroup(p.pgid, syscall.SIGKILL)
		waitGroupExit(p.pgid, time.Now().Add(sigkillReapWait))
	}
}

// Shutdown はリーダーの自然な終了を wait まで待ち、終わらないか子孫が残っていれば Terminate する。
// 待つうちにリーダーが終わったら true。
func (p *Proc) Shutdown(wait time.Duration) bool {
	t := time.NewTimer(wait)
	defer t.Stop()
	exited := false
	select {
	case <-p.waited:
		exited = true
	case <-t.C:
	}
	if !exited || GroupAlive(p.pgid) {
		p.Terminate(AbortGrace)
	}
	return exited
}

// Close は親側のパイプを閉じる。
func (p *Proc) Close() {
	for _, f := range []*os.File{p.Stdin, p.Stdout, p.Stderr} {
		if f != nil {
			f.Close()
		}
	}
}

func signalGroup(pgid int, sig syscall.Signal) {
	if err := syscall.Kill(-pgid, sig); err != nil && !errors.Is(err, syscall.ESRCH) {
		slog.Warn("プロセスグループへシグナルを送れません", "pgid", pgid, "signal", sig, "error", err)
	}
}

// GroupAlive はプロセスグループに、ゾンビではないプロセスが残っているか。
func GroupAlive(pgid int) bool {
	if err := syscall.Kill(-pgid, 0); errors.Is(err, syscall.ESRCH) {
		return false
	}
	alive, ok := groupAliveInProc(pgid, "/proc")
	if !ok {
		return true
	}
	return alive
}

// groupAliveInProc は /proc を見て、グループにゾンビ以外のプロセスがいるか調べる。読めなければ ok=false。
func groupAliveInProc(pgid int, procDir string) (alive, ok bool) {
	entries, err := os.ReadDir(procDir)
	if err != nil {
		return false, false
	}
	for _, e := range entries {
		if _, err := strconv.Atoi(e.Name()); err != nil {
			continue
		}
		b, err := os.ReadFile(procDir + "/" + e.Name() + "/stat")
		if err != nil {
			continue
		}
		state, pg, ok := parseProcStat(string(b))
		if ok && pg == pgid && state != 'Z' && state != 'X' {
			return true, true
		}
	}
	return false, true
}

// parseProcStat は /proc/<pid>/stat から状態とプロセスグループを取り出す。comm に空白や括弧があってもよい。
func parseProcStat(s string) (state byte, pgrp int, ok bool) {
	i := strings.LastIndexByte(s, ')')
	if i < 0 {
		return 0, 0, false
	}
	f := strings.Fields(s[i+1:])
	// state ppid pgrp
	if len(f) < 3 || len(f[0]) != 1 {
		return 0, 0, false
	}
	pg, err := strconv.Atoi(f[2])
	if err != nil {
		return 0, 0, false
	}
	return f[0][0], pg, true
}

func waitGroupExit(pgid int, deadline time.Time) bool {
	for {
		if !GroupAlive(pgid) {
			return true
		}
		if !time.Now().Before(deadline) {
			return false
		}
		time.Sleep(min(groupPollInterval, time.Until(deadline)))
	}
}

// ErrLineTooLong は 1 行が上限を超えたことを表す。
var ErrLineTooLong = errors.New("1 行が上限を超えました")

// ReadLine は LF だけを区切りに 1 行読む（行末の CR は除く）。
// 何も読めずに終わったら io.EOF。1 行が max バイトを超えたら KindProtocol、UTF-8 でなければ KindProtocol。
func ReadLine(r *bufio.Reader, max int, label string) (string, error) {
	tooLong := func() error {
		return Errorf(KindProtocol, "%s の 1 行が上限（%d バイト）を超えました", label, max)
	}
	var buf []byte
	for {
		chunk, err := r.ReadSlice('\n')
		buf = append(buf, chunk...)
		if err == bufio.ErrBufferFull {
			// 行末の CR の 1 バイトぶんは上限に数えない
			if len(buf) > max+1 {
				discardLine(r)
				return "", tooLong()
			}
			continue
		}
		if err != nil && err != io.EOF {
			return "", &Error{Kind: KindIO, Err: err}
		}
		if err == io.EOF && len(buf) == 0 {
			return "", io.EOF
		}
		line := bytes.TrimSuffix(bytes.TrimSuffix(buf, []byte("\n")), []byte("\r"))
		if len(line) > max {
			return "", tooLong()
		}
		if !utf8.Valid(line) {
			return "", Errorf(KindProtocol, "%s 出力が UTF-8 ではありません", label)
		}
		return string(line), nil
	}
}

func discardLine(r *bufio.Reader) {
	for {
		_, err := r.ReadSlice('\n')
		if err != bufio.ErrBufferFull {
			return
		}
	}
}

// TailBuffer は書かれたものの末尾だけを持つ。
type TailBuffer struct {
	mu  sync.Mutex
	max int
	b   []byte
}

// NewTailBuffer は末尾 max バイトを持つ TailBuffer を作る。
func NewTailBuffer(max int) *TailBuffer { return &TailBuffer{max: max} }

func (t *TailBuffer) Write(p []byte) (int, error) {
	t.mu.Lock()
	defer t.mu.Unlock()
	t.b = append(t.b, p...)
	if over := len(t.b) - t.max; over > 0 {
		t.b = append(t.b[:0], t.b[over:]...)
	}
	return len(p), nil
}

// String は末尾を文字列で返す（前後の空白は除く）。
func (t *TailBuffer) String() string {
	t.mu.Lock()
	defer t.mu.Unlock()
	return strings.TrimSpace(strings.ToValidUTF8(string(t.b), "�"))
}

// DrainStderr は r を読み切り、末尾を持つ。読み終わると done が閉じる。
func DrainStderr(r io.Reader) (tail *TailBuffer, done <-chan struct{}) {
	tail = NewTailBuffer(maxStderrTail)
	ch := make(chan struct{})
	go func() {
		defer close(ch)
		if r != nil {
			_, _ = io.Copy(tail, r)
		}
	}()
	return tail, ch
}

// TruncateChars は s を先頭 max 文字にし、切ったら「…」を付ける。
func TruncateChars(s string, max int) string {
	n := 0
	for i := range s {
		if n == max {
			return s[:i] + "…"
		}
		n++
	}
	return s
}

// CountUnifiedDiffLines は unified diff の追加行と削除行を数える。
func CountUnifiedDiffLines(patch string) (added, removed uint64) {
	inHunk := false
	for line := range strings.Lines(patch) {
		line = strings.TrimRight(line, "\r\n")
		switch {
		case strings.HasPrefix(line, "@@"):
			inHunk = true
		case !inHunk:
		case strings.HasPrefix(line, "diff --git "):
			inHunk = false
		case strings.HasPrefix(line, "+"):
			added++
		case strings.HasPrefix(line, "-"):
			removed++
		}
	}
	return added, removed
}

// WriteLine は 1 行の JSON を改行付きで書く。
func WriteLine(w io.Writer, line []byte) error {
	if _, err := w.Write(append(line, '\n')); err != nil {
		return fmt.Errorf("標準入力へ書けません: %w", err)
	}
	return nil
}

// LineResult は ReadLines が送る 1 行。Err は最後に 1 回だけ（EOF を含む）。
type LineResult struct {
	Line string
	Err  error
}

// ReadLines は r を 1 行ずつ送る。エラー（EOF を含む）を送ったら終わる。quit が閉じたら送らずに終わる。
func ReadLines(r io.Reader, limit int, label string, quit <-chan struct{}) <-chan LineResult {
	ch := make(chan LineResult)
	go func() {
		br := bufio.NewReaderSize(r, 64*1024)
		for {
			line, err := ReadLine(br, limit, label)
			select {
			case ch <- LineResult{line, err}:
			case <-quit:
				return
			}
			if err != nil {
				return
			}
		}
	}()
	return ch
}
