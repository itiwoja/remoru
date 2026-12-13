// Package shell は `!` のコマンド（shell.exec / shell.chunk / shell.exit / shell.abort / shell.output）。
//
// 仕様は docs/design/05_api.md「AI・チャット・シェル」・01「シェル」・04「メッセージ」。
// コマンドはワークツリーを cwd にして `sh -c` で動かし、プロセスグループを分けて中断できるようにする。
package shell

import (
	"context"
	"errors"
	"log/slog"
	"os"
	"os/exec"
	"sync"
	"syscall"
	"time"
	"unicode/utf8"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/host/internal/id"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/host/internal/utf8stream"
	"github.com/itiwoja/remoru/internal/protocol"
)

const (
	readBufSize = store.ShellChunkSize
	// storeFlushBytes を貯めたら履歴へ書く
	storeFlushBytes = store.ShellChunkSize * 4
	// storeFlushInterval ごとに、少しずつの出力も履歴へ書く
	storeFlushInterval = 100 * time.Millisecond
	// outputPageBytes は shell.output の 1 ページ（JSON のエスケープで 6 倍になっても 16 MiB に収まる）
	outputPageBytes = 256 << 10
)

// テストで短くするため var にしている。
var (
	// abortKillGrace は SIGINT のあと、グループが残っていれば SIGKILL するまでの猶予。
	// `&` で起動した子は SIGINT を無視するので、SIGINT だけでは止まらない
	abortKillGrace = 3 * time.Second
	// pipeDrainTimeout は本体の終了後もパイプを読み続ける上限。`npm run dev &` のように
	// バックグラウンドの子孫がパイプを持ち続けても、これを過ぎたら shell.exit を確定させる
	pipeDrainTimeout = 2 * time.Second
)

type runEntry struct {
	sessionID string
	abort     chan struct{}
	abortOnce sync.Once
	done      chan struct{} // shell.exit を記録し終えたら閉じる
}

func (e *runEntry) requestAbort() { e.abortOnce.Do(func() { close(e.abort) }) }

// Runner はシェルの実行を管理する。dispatch.RunControl を満たす。
type Runner struct {
	dc *dispatch.Context

	mu   sync.Mutex
	runs map[string]*runEntry

	// beforeRegister はテストで登録の直前に止めるためのもの。
	beforeRegister func()
}

// New は Runner を作り、実行を止める口として dc に登録する。
func New(dc *dispatch.Context) *Runner {
	r := &Runner{dc: dc, runs: map[string]*runEntry{}}
	dc.AddRunControl(r)
	return r
}

// ActiveRuns は動いているシェルの一覧（conn.welcome・host.status 用）。
func (r *Runner) ActiveRuns() []protocol.ActiveRun {
	r.mu.Lock()
	defer r.mu.Unlock()
	out := make([]protocol.ActiveRun, 0, len(r.runs))
	for runID, e := range r.runs {
		out = append(out, protocol.ActiveRun{RunID: runID, SessionID: e.sessionID, Kind: protocol.RunKindShell})
	}
	return out
}

// AbortSessionsAndWait は sessionIDs のシェルをすべて中断し（shell.abort と同じ）、shell.exit の記録まで待つ。
func (r *Runner) AbortSessionsAndWait(sessionIDs []string, timeout time.Duration) bool {
	want := map[string]bool{}
	for _, s := range sessionIDs {
		want[s] = true
	}
	var waits []chan struct{}
	r.mu.Lock()
	for _, e := range r.runs {
		if want[e.sessionID] {
			e.requestAbort()
			waits = append(waits, e.done)
		}
	}
	r.mu.Unlock()
	deadline := time.NewTimer(timeout)
	defer deadline.Stop()
	for _, w := range waits {
		select {
		case <-w:
		case <-deadline.C:
			slog.Warn("シェルの中断が期限内に終わりませんでした", "sessions", sessionIDs, "timeout", timeout)
			return false
		}
	}
	return true
}

// Handle は shell.* を処理する。
func (r *Runner) Handle(ctx context.Context, req protocol.Envelope) {
	switch req.Type {
	case "shell.exec":
		r.exec(ctx, req)
	case "shell.abort":
		r.abort(req)
	case "shell.output":
		r.output(ctx, req)
	default:
		r.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "未対応のメッセージ種別です: "+req.Type, nil)
	}
}

func (r *Runner) abort(req protocol.Envelope) {
	var p protocol.ShellAbort
	if !r.dc.Decode(req, &p) {
		return
	}
	r.mu.Lock()
	if e, ok := r.runs[p.RunID]; ok {
		e.requestAbort()
	}
	r.mu.Unlock()
	// 終わっている・知らない runId でも成功を返す
	r.dc.ReplyEmpty(req)
}

// output は終わったシェルの出力をバイト単位のページで返す。
func (r *Runner) output(ctx context.Context, req protocol.Envelope) {
	var p protocol.ShellOutput
	if !r.dc.Decode(req, &p) {
		return
	}
	if p.Offset > 1<<40 {
		r.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "offset が大きすぎます", nil)
		return
	}
	msg, err := r.dc.Store.GetMessage(ctx, p.SessionID, p.Seq)
	if errors.Is(err, store.ErrNotFound) || (err == nil && msg.Kind != protocol.HistKindShell) {
		r.dc.ReplyError(req, protocol.ErrorCodeNotFound, "シェル履歴が見つかりません", nil)
		return
	} else if err != nil {
		r.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
		return
	}
	// 実行中は先頭が捨てられて offset がずれるので読ませない
	if msg.Status == protocol.HistStatusRunning {
		r.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "実行中の出力は読み取れません", nil)
		return
	}
	b, hasMore, err := r.dc.Store.ReadShellOutputPage(ctx, p.SessionID, p.Seq, int(p.Offset), outputPageBytes)
	if err != nil {
		r.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
		return
	}
	// ページの末尾で割れた文字は次のページに回す（不正なバイトは U+FFFD）
	if hasMore {
		b = trimIncompleteTail(b)
	}
	if len(b) == 0 {
		hasMore = false
	}
	resp := protocol.ShellOutputResponse{Data: toValidUTF8(b)}
	if hasMore {
		next := p.Offset + uint64(len(b))
		resp.NextOffset = &next
	}
	r.dc.ReplyOK(req, resp)
}

// trimIncompleteTail は末尾の途中で切れた文字だけを落とす。
func trimIncompleteTail(b []byte) []byte {
	for i := 1; i <= utf8.UTFMax && i <= len(b); i++ {
		start := len(b) - i
		if !utf8.RuneStart(b[start]) {
			continue
		}
		if !utf8.FullRune(b[start:]) {
			return b[:start]
		}
		break
	}
	return b
}

func toValidUTF8(b []byte) string {
	var d utf8stream.Decoder
	return d.Push(b) + d.Finish()
}

func (r *Runner) exec(ctx context.Context, req protocol.Envelope) {
	var p protocol.ShellExec
	if !r.dc.Decode(req, &p) {
		return
	}
	if len(trimSpace(p.Command)) == 0 {
		r.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "実行するコマンドが空です", nil)
		return
	}
	// 巻き戻し・削除の最中なら断る。取った枠は実行中の一覧に載せ終えるまで持つ
	release := r.dc.Gate.TryStart(p.SessionID)
	if release == nil {
		r.dc.ReplyError(req, protocol.ErrorCodeInternal, "このセッションは巻き戻し中のためシェルを実行できません", nil)
		return
	}
	defer release()
	sess, err := r.dc.Store.GetSession(ctx, p.SessionID)
	if errors.Is(err, store.ErrNotFound) {
		r.dc.ReplyError(req, protocol.ErrorCodeNotFound, "指定されたセッションが見つかりません", nil)
		return
	} else if err != nil {
		r.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
		return
	}
	if fi, err := os.Stat(sess.WorktreePath); err != nil || !fi.IsDir() {
		r.dc.ReplyError(req, protocol.ErrorCodeNotFound, "ワークツリーのディレクトリが存在しません", nil)
		return
	}
	watch := r.dc.BeginFileWatch(sess.ID, sess.WorktreePath)
	proc, err := start(p.Command, sess.WorktreePath)
	if err != nil {
		if watch != nil {
			watch.Finish(ctx, nil)
		}
		r.dc.ReplyError(req, protocol.ErrorCodeInternal, "シェルの起動に失敗しました: "+err.Error(), nil)
		return
	}
	msg, err := r.dc.Store.AppendMessage(ctx, sess.ID, store.NewMessage{
		Role: protocol.HistRoleUser, Kind: protocol.HistKindShell, Content: p.Command,
		Status: protocol.HistStatusRunning, CreatedAt: time.Now().UnixMilli(),
	})
	if err != nil {
		proc.kill()
		if watch != nil {
			watch.Finish(ctx, nil)
		}
		r.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
		return
	}
	runID := id.New()
	e := &runEntry{sessionID: sess.ID, abort: make(chan struct{}), done: make(chan struct{})}
	if r.beforeRegister != nil {
		r.beforeRegister()
	}
	r.mu.Lock()
	r.runs[runID] = e
	r.mu.Unlock()
	release()
	r.dc.Out.NotifyStatusChanged()
	r.dc.ReplyOK(req, protocol.ShellExecResponse{RunID: runID})
	go func() {
		defer close(e.done)
		t := &task{r: r, sessionID: sess.ID, runID: runID, seq: msg.Seq, proc: proc, entry: e, watch: watch}
		t.run(context.WithoutCancel(ctx))
	}()
}

func trimSpace(s string) string {
	start, end := 0, len(s)
	for start < end && (s[start] == ' ' || s[start] == '\t' || s[start] == '\n' || s[start] == '\r') {
		start++
	}
	for end > start && (s[end-1] == ' ' || s[end-1] == '\t' || s[end-1] == '\n' || s[end-1] == '\r') {
		end--
	}
	return s[start:end]
}

// process は起動した sh と、その出力のパイプ。
type process struct {
	cmd            *exec.Cmd
	stdout, stderr *os.File
	pgid           int
}

func start(command, dir string) (*process, error) {
	outR, outW, err := os.Pipe()
	if err != nil {
		return nil, err
	}
	errR, errW, err := os.Pipe()
	if err != nil {
		outR.Close()
		outW.Close()
		return nil, err
	}
	cmd := exec.Command("sh", "-c", command)
	cmd.Dir = dir
	cmd.Stdout, cmd.Stderr = outW, errW
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	err = cmd.Start()
	outW.Close()
	errW.Close()
	if err != nil {
		outR.Close()
		errR.Close()
		return nil, err
	}
	return &process{cmd: cmd, stdout: outR, stderr: errR, pgid: cmd.Process.Pid}, nil
}

// signal はプロセスグループへシグナルを送る。グループがもう無ければ何もしない。
func (p *process) signal(sig syscall.Signal) {
	if p.pgid <= 0 || p.pgid == syscall.Getpgrp() {
		return
	}
	if syscall.Kill(-p.pgid, 0) != nil {
		return
	}
	if err := syscall.Kill(-p.pgid, sig); err != nil && !errors.Is(err, syscall.ESRCH) {
		slog.Debug("プロセスグループへのシグナルに失敗しました", "pgid", p.pgid, "signal", sig, "error", err)
	}
}

func (p *process) kill() {
	p.signal(syscall.SIGKILL)
	p.cmd.Wait()
	p.stdout.Close()
	p.stderr.Close()
}

// exitCode は終了コード。シグナルで終わったら 128＋シグナル番号。
func exitCode(state *os.ProcessState) *int64 {
	if state == nil {
		return nil
	}
	ws, ok := state.Sys().(syscall.WaitStatus)
	var c int64
	switch {
	case ok && ws.Signaled():
		c = 128 + int64(ws.Signal())
	case state.ExitCode() >= 0:
		c = int64(state.ExitCode())
	default:
		return nil
	}
	return &c
}
