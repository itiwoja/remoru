package shell

import (
	"context"
	"log/slog"
	"os"
	"syscall"
	"time"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/host/internal/utf8stream"
	"github.com/itiwoja/remoru/internal/protocol"
)

// task は 1 回のシェルの実行。
type task struct {
	r         *Runner
	sessionID string
	runID     string
	seq       uint64
	proc      *process
	entry     *runEntry
	watch     dispatch.Run

	pending        []byte
	storeTruncated bool
}

type readResult struct {
	stream int // 0 = stdout, 1 = stderr
	data   []byte
	eof    bool
}

func (t *task) chunk(data string) {
	out := t.r.dc.Out
	out.SendChunk(t.runID, out.Event("shell.chunk", protocol.ShellChunk{SessionID: t.sessionID, RunID: t.runID, Data: data}))
}

func (t *task) flush(ctx context.Context) {
	if len(t.pending) == 0 {
		return
	}
	data := t.pending
	t.pending = nil
	st, err := t.r.dc.Store.AppendShellOutput(ctx, t.sessionID, t.seq, data)
	if err != nil {
		slog.Warn("シェルの出力を履歴に保存できません", "session", t.sessionID, "seq", t.seq, "error", err)
		return
	}
	t.storeTruncated = t.storeTruncated || st.Truncated
}

func readPipe(f *os.File, stream int, out chan<- readResult, stop <-chan struct{}) {
	buf := make([]byte, readBufSize)
	for {
		n, err := f.Read(buf)
		if n > 0 {
			select {
			case out <- readResult{stream: stream, data: append([]byte(nil), buf[:n]...)}:
			case <-stop:
				return
			}
		}
		if err != nil {
			select {
			case out <- readResult{stream: stream, eof: true}:
			case <-stop:
			}
			return
		}
	}
}

func (t *task) run(ctx context.Context) {
	defer t.r.dc.Out.FinishRun(t.runID)
	p := t.proc
	stop := make(chan struct{})
	defer close(stop)
	reads := make(chan readResult, 4)
	go readPipe(p.stdout, 0, reads, stop)
	go readPipe(p.stderr, 1, reads, stop)
	waited := make(chan *os.ProcessState, 1)
	go func() {
		p.cmd.Wait() // Stdout・Stderr は *os.File なので、パイプの読み取りは待たない
		waited <- p.cmd.ProcessState
	}()

	decs := [2]utf8stream.Decoder{}
	open := 2
	var state *os.ProcessState
	exited := false
	aborted := false
	abortCh := (<-chan struct{})(t.entry.abort)
	var killTimer, drainTimer <-chan time.Time
	var killAt time.Time
	var flushTimer <-chan time.Time

	closePipes := func() {
		for i := range decs {
			if tail := decs[i].Finish(); tail != "" {
				t.chunk(tail)
			}
		}
		p.stdout.Close()
		p.stderr.Close()
		open = 0
	}
	armDrain := func() {
		d := pipeDrainTimeout
		if !killAt.IsZero() {
			d = max(d, time.Until(killAt)+pipeDrainTimeout)
		}
		drainTimer = time.After(d)
	}

	for open > 0 || !exited {
		select {
		case <-abortCh:
			abortCh = nil
			aborted = true
			p.signal(syscall.SIGINT)
			killAt = time.Now().Add(abortKillGrace)
			killTimer = time.After(abortKillGrace)
			if exited {
				armDrain()
			}
		case state = <-waited:
			exited = true
			armDrain()
		case <-killTimer:
			killTimer = nil
			killAt = time.Time{}
			// SIGINT を無視する子孫が残っていればグループごと止める
			p.signal(syscall.SIGKILL)
		case <-drainTimer:
			drainTimer = nil
			closePipes()
		case res := <-reads:
			if res.eof {
				if tail := decs[res.stream].Finish(); tail != "" {
					t.chunk(tail)
				}
				open--
				continue
			}
			t.pending = append(t.pending, res.data...)
			if s := decs[res.stream].Push(res.data); s != "" {
				t.chunk(s)
			}
			if len(t.pending) >= storeFlushBytes {
				t.flush(ctx)
				flushTimer = nil
			} else if flushTimer == nil {
				flushTimer = time.After(storeFlushInterval)
			}
		case <-flushTimer:
			flushTimer = nil
			t.flush(ctx)
		}
	}
	p.stdout.Close()
	p.stderr.Close()
	// SIGKILL の期限より先に抜けた（パイプを持たない子孫が残っているかもしれない）ら、期限のあとに止める
	if !killAt.IsZero() {
		go func() {
			time.Sleep(time.Until(killAt))
			p.signal(syscall.SIGKILL)
		}()
	}
	t.flush(ctx)

	status, histStatus := protocol.ShellExitStatusExited, protocol.HistStatusComplete
	code := exitCode(state)
	if aborted {
		status, histStatus, code = protocol.ShellExitStatusAborted, protocol.HistStatusInterrupted, nil
	}
	if _, err := t.r.dc.Store.UpdateMessageStatus(ctx, t.sessionID, t.seq, histStatus, code); err != nil {
		slog.Warn("シェルのメッセージの状態を更新できません", "session", t.sessionID, "seq", t.seq, "error", err)
	}
	truncated := t.storeTruncated || t.r.dc.Out.RunChunksTruncated(t.runID)
	t.r.dc.JournalEvent(ctx, "shell.exit", protocol.ShellExit{SessionID: t.sessionID, RunID: t.runID, Status: status, ExitCode: code, Truncated: truncated})
	// 状態の更新と shell.exit の記録を終えてから一覧から外す（記録の途中で中断の対象から漏らさない）
	t.r.mu.Lock()
	delete(t.r.runs, t.runID)
	t.r.mu.Unlock()
	t.r.dc.Out.NotifyStatusChanged()
	if t.watch != nil {
		t.watch.Finish(ctx, t.r.dc.Out)
	}
}
