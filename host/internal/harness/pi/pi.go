// Package pi は Pi の CLI（`pi --mode rpc`）を使う Harness。
//
// 仕様：docs/design/03_architecture.md「技術」の Pi・ハーネスの中断。
// Pi の RPC は標準入出力の 1 行 1 JSON（LF 区切り）で、get_available_models・get_commands・get_state・prompt を使う。
package pi

import (
	"bufio"
	"context"
	"encoding/json/v2"
	"errors"
	"io"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

const (
	// get_available_models など 1 回きりの RPC の期限
	defaultRPCTimeout = 15 * time.Second
	// 正常に終わったあと、標準入力を閉じてから Pi が自分で終わるのを待つ時間
	shutdownWait = 2 * time.Second
)

// RPC の 1 行の上限（テストで小さくする）
var maxLineBytes = 32 * 1024 * 1024

// Pi は Pi の CLI を使う Harness。
type Pi struct {
	// コマンド名かパス。既定は "pi"
	Command string
	// Pi の設定ディレクトリ。既定は ~/.pi/agent（ユーザーの pi-config）。
	// 空ならホーム配下の .pi/agent を使う。
	AgentDir string
	// 起動時に足す引数（テスト用）
	ExtraArgs []string
	// 1 回きりの RPC の期限
	RPCTimeout time.Duration
	// ログインの補助スクリプトを動かす node。既定は "node"
	Node string
	// Pi のパッケージのディレクトリ。空なら pi の実体から探す
	PackageDir string
	// 使用量 API のベース URL 上書き（テスト用。キーはプロバイダー ID）
	UsageBaseURLs map[string]string
	// 使用量 API に使う HTTP クライアント（テスト用）
	HTTPClient *http.Client

	cacheOnce sync.Once
	logins    *loginCache
}

// New は PATH の pi を使う Pi を作る。
func New() *Pi { return &Pi{Command: "pi", RPCTimeout: defaultRPCTimeout} }

// Kind は Pi。
func (*Pi) Kind() protocol.HarnessKind { return protocol.HarnessKindPi }

// Models は get_available_models のモデルを返す。
func (p *Pi) Models(ctx context.Context) ([]protocol.AiModel, error) {
	args := append(p.withAgentDir([]string{"--mode", "rpc", "--no-session"}), p.ExtraArgs...)
	line, err := p.queryRPC(ctx, "", args, rpcIDModels, "get_available_models")
	if err != nil {
		return nil, err
	}
	return parseModels(line)
}

// Commands は cwd で get_commands を呼んで使えるスラッシュコマンドを返す。
// 拡張・プロンプトテンプレート・スキルのコマンドが `/名前` で prompt として送れる。
// 起動は実行時と同じ設定（--agent-dir）でそろえる。
func (p *Pi) Commands(ctx context.Context, cwd string) ([]protocol.AiCommand, error) {
	args := append(p.withAgentDir([]string{"--mode", "rpc", "--no-session"}), p.ExtraArgs...)
	line, err := p.queryRPC(ctx, cwd, args, rpcIDCommands, "get_commands")
	if err != nil {
		return nil, err
	}
	return parseCommands(line)
}

// Resume は cwd の最新の会話を開き、その会話 ID を返す。
func (p *Pi) Resume(ctx context.Context, cwd string) (string, error) {
	args := append(p.withAgentDir([]string{"--mode", "rpc", "--continue"}), p.ExtraArgs...)
	line, err := p.queryRPC(ctx, cwd, args, rpcIDState, "get_state")
	if err != nil {
		return "", err
	}
	o, err := decodeObj(line)
	if err != nil {
		return "", err
	}
	if ok, _ := o.boolean("success"); !ok {
		msg, _ := o.str("error")
		if msg == "" {
			msg = "再開できる会話がありません"
		}
		return "", harness.Errorf(harness.KindNotFound, "%s", msg)
	}
	sid := o.sub("data").s("sessionId")
	if sid == "" {
		return "", harness.Errorf(harness.KindNotFound, "再開できる会話がありません")
	}
	return sid, nil
}

// agentDir は Pi に渡す --agent-dir の値を返す。ホームが取れなければ空を返す。
func (p *Pi) agentDir() string {
	if p.AgentDir != "" {
		return p.AgentDir
	}
	home, err := os.UserHomeDir()
	if err != nil || home == "" {
		return ""
	}
	return filepath.Join(home, ".pi", "agent")
}

// withAgentDir はすべての Pi CLI 起動にホストの設定ディレクトリを明示する。
func (p *Pi) withAgentDir(args []string) []string {
	if dir := p.agentDir(); dir != "" {
		return append([]string{"--agent-dir", dir}, args...)
	}
	return args
}

// Start は `pi --mode rpc` を起動し、get_state と prompt を送る。
// 設定はユーザーの pi-config（~/.pi/agent）を --agent-dir で明示して読み込む。
func (p *Pi) Start(req harness.RunRequest) (*harness.Run, error) {
	bin, err := harness.ResolveBinary(p.Command)
	if err != nil {
		return nil, err
	}
	args := p.withAgentDir(buildRunArgs(req))
	cmd := exec.Command(bin, append(args, p.ExtraArgs...)...)
	cmd.Dir = req.Cwd
	proc, err := harness.Start(cmd, harness.Pipes{Stdin: true, Stdout: true, Stderr: true})
	if err != nil {
		return nil, err
	}
	run, w := harness.NewRun()
	go drive(proc, req, maxLineBytes, w)
	return run, nil
}

func (p *Pi) rpcTimeout() time.Duration {
	if p.RPCTimeout > 0 {
		return p.RPCTimeout
	}
	return defaultRPCTimeout
}

type lineResult struct {
	line string
	err  error
}

// readLines は stdout を 1 行ずつ送る。エラー（EOF を含む）を送ったら終わる。quit が閉じたら送らずに終わる。
func readLines(r io.Reader, limit int, quit <-chan struct{}) <-chan lineResult {
	ch := make(chan lineResult)
	go func() {
		br := bufio.NewReaderSize(r, 64*1024)
		for {
			line, err := harness.ReadLine(br, limit, "RPC")
			select {
			case ch <- lineResult{line, err}:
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

// queryRPC は pi を 1 回起動して rpcType（get_available_models など）の応答行を取る。
func (p *Pi) queryRPC(ctx context.Context, cwd string, args []string, rpcID, rpcType string) (string, error) {
	bin, err := harness.ResolveBinary(p.Command)
	if err != nil {
		return "", err
	}
	cmd := exec.Command(bin, args...)
	cmd.Dir = cwd
	proc, err := harness.Start(cmd, harness.Pipes{Stdin: true, Stdout: true, Stderr: true})
	if err != nil {
		return "", err
	}
	defer proc.Close()
	tail, tailDone := harness.DrainStderr(proc.Stderr)
	req, _ := json.Marshal(map[string]string{"id": rpcID, "type": rpcType})
	if err := harness.WriteLine(proc.Stdin, req); err != nil && !errors.Is(err, syscall.EPIPE) {
		proc.Terminate(harness.AbortGrace)
		return "", &harness.Error{Kind: harness.KindIO, Err: err}
	}
	// 応答の前に標準入力を閉じると Pi が終わり始めるので、開けたまま待つ
	quit := make(chan struct{})
	defer close(quit)
	lines := readLines(proc.Stdout, maxLineBytes, quit)
	timer := time.NewTimer(p.rpcTimeout())
	defer timer.Stop()
	var line string
	err = nil
wait:
	for {
		select {
		case <-ctx.Done():
			err = ctx.Err()
			break wait
		case <-timer.C:
			err = &harness.Error{Kind: harness.KindProtocol, Msg: rpcType + " の応答がタイムアウトしました"}
			break wait
		case lr := <-lines:
			if lr.err == io.EOF {
				err = harness.Errorf(harness.KindProtocol, "get_available_models の応答を受け取る前に Pi が終了しました")
				break wait
			}
			if lr.err != nil {
				err = lr.err
				break wait
			}
			if strings.TrimSpace(lr.line) == "" {
				continue
			}
			o, derr := decodeObj(lr.line)
			if derr != nil {
				err = derr
				break wait
			}
			if o.s("type") != "response" {
				continue
			}
			command := o.s("command")
			id, hasID := o.str("id")
			success, _ := o.boolean("success")
			matches := command == rpcType && hasID && id == rpcID
			parseErr := command == "parse" && !success && (!hasID || id == rpcID)
			if matches || parseErr {
				line = lr.line
				break wait
			}
		}
	}
	// うまくいったら標準入力を閉じて終わらせる。だめならグループごと止める
	proc.Stdin.Close()
	if err == nil {
		proc.Shutdown(shutdownWait)
		return line, nil
	}
	proc.Terminate(harness.AbortGrace)
	var he *harness.Error
	if errors.As(err, &he) && he.Kind == harness.KindProtocol {
		select {
		case <-tailDone:
		case <-time.After(shutdownWait):
		}
		if t := tail.String(); t != "" {
			return "", &harness.Error{Kind: harness.KindProtocol, Msg: he.Msg + "（stderr: " + t + "）"}
		}
	}
	return "", err
}

// drive は 1 回の実行を動かす。どう終わっても最後に Finish を 1 回だけ呼ぶ。
func drive(proc *harness.Proc, req harness.RunRequest, lineLimit int, w *harness.RunWriter) {
	defer proc.Close()
	parser := newParser()
	if req.Compact {
		parser = newCompactParser()
	}
	tail, tailDone := harness.DrainStderr(proc.Stderr)
	stop := func(d harness.Done) {
		proc.Stdin.Close()
		proc.Terminate(harness.AbortGrace)
		w.Finish(d)
	}
	select {
	case <-w.Aborted():
		stop(harness.Aborted(nil))
		return
	default:
	}
	// 両方向のパイプが詰まらないよう、書き込みは読み取りと並べて行う。
	// Pi は標準入力が閉じると終わり始めるので、書き終えても閉じない
	go func() {
		state, _ := json.Marshal(map[string]string{"id": rpcIDState, "type": "get_state"})
		var prompt []byte
		if req.Compact {
			cmd := map[string]string{"id": rpcIDCompact, "type": "compact"}
			if req.Instructions != "" {
				cmd["customInstructions"] = req.Instructions
			}
			prompt, _ = json.Marshal(cmd)
		} else {
			prompt, _ = json.Marshal(map[string]string{"id": rpcIDPrompt, "type": "prompt", "message": req.Text})
		}
		if harness.WriteLine(proc.Stdin, state) == nil {
			_ = harness.WriteLine(proc.Stdin, prompt)
		}
	}()
	quit := make(chan struct{})
	defer close(quit)
	lines := readLines(proc.Stdout, lineLimit, quit)
	for {
		var lr lineResult
		select {
		case <-w.Aborted():
			stop(harness.Aborted(parser.usage()))
			return
		case lr = <-lines:
		}
		if lr.err == io.EOF {
			proc.Stdin.Close()
			status := ""
			if proc.Shutdown(shutdownWait) {
				status = proc.StatusText()
			}
			select {
			case <-tailDone:
			case <-time.After(shutdownWait):
			}
			w.Finish(parser.finishOnEOF(status, tail.String()))
			return
		}
		if lr.err != nil {
			he := harness.AsError(lr.err)
			stop(harness.Failed(he.Code(), he.Error(), parser.usage()))
			return
		}
		res, err := parser.feed(lr.line)
		if err != nil {
			he := harness.AsError(err)
			stop(harness.Failed(he.Code(), he.Error(), parser.usage()))
			return
		}
		for _, ev := range res.events {
			if !w.Send(ev) {
				stop(harness.Aborted(parser.usage()))
				return
			}
		}
		if res.done != nil {
			proc.Stdin.Close()
			proc.Shutdown(shutdownWait)
			w.Finish(*res.done)
			return
		}
	}
}
