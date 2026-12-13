// Package pi は Pi の CLI（`pi --mode rpc`）を使う Harness。
//
// 仕様：docs/design/03_architecture.md「技術」の Pi・ハーネスの中断。
// Pi の RPC は標準入出力の 1 行 1 JSON（LF 区切り）で、get_available_models・get_state・prompt を使う。
package pi

import (
	"bufio"
	"context"
	"encoding/json/v2"
	"errors"
	"io"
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
	// get_available_models など 1 回きりの RPC と、認証 URL を待つ期限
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
	// 起動時に足す引数（テスト用）
	ExtraArgs []string
	// 1 回きりの RPC と認証 URL を待つ期限
	RPCTimeout time.Duration
	// auth.json の場所。空なら PI_CODING_AGENT_DIR か ~/.pi/agent
	AuthPath string

	authMu sync.Mutex
}

// New は PATH の pi を使う Pi を作る。
func New() *Pi { return &Pi{Command: "pi", RPCTimeout: defaultRPCTimeout} }

// Kind は Pi。
func (*Pi) Kind() protocol.HarnessKind { return protocol.HarnessKindPi }

// Models は get_available_models のモデルを返す。
func (p *Pi) Models(ctx context.Context) ([]protocol.AiModel, error) {
	line, err := p.queryModels(ctx)
	if err != nil {
		return nil, err
	}
	return parseModels(line)
}

// SigninStatus はプロバイダごとのサインイン状態を返す。モデルが 1 つでも出るプロバイダをサインイン済みとみなす。
func (p *Pi) SigninStatus(ctx context.Context) ([]protocol.HarnessStatus, error) {
	line, err := p.queryModels(ctx)
	if err != nil {
		return nil, err
	}
	return parseSigninStatus(line)
}

// SigninBegin は PTY で `pi auth login <provider> --no-browser` を起動し、認証 URL を返す。
func (p *Pi) SigninBegin(ctx context.Context, provider string) (harness.SigninBeginResult, error) {
	if provider == "" {
		return harness.SigninBeginResult{}, harness.Errorf(harness.KindInvalidParam, "Pi のサインインには provider の指定が必要です")
	}
	provider, err := harness.ValidateProvider(provider)
	if err != nil {
		return harness.SigninBeginResult{}, err
	}
	statuses, err := p.SigninStatus(ctx)
	if cerr := ctx.Err(); cerr != nil {
		return harness.SigninBeginResult{}, cerr
	}
	if err != nil {
		return harness.SigninBeginResult{}, err
	}
	for _, s := range statuses {
		if s.Provider != nil && *s.Provider == provider && s.SignedIn {
			return harness.SigninBeginResult{AlreadySignedIn: true}, nil
		}
	}
	bin, err := harness.ResolveBinary(p.Command)
	if err != nil {
		return harness.SigninBeginResult{}, err
	}
	cmd := exec.Command(bin, "auth", "login", provider, "--no-browser")
	pending, err := harness.StartPTYSignin(ctx, cmd, p.rpcTimeout(), "Pi")
	if err != nil {
		return harness.SigninBeginResult{}, err
	}
	return harness.SigninBeginResult{Pending: pending}, nil
}

// SigninToken は API キーを Pi の auth.json に `{"type":"api_key","key":…}` で書く。
func (p *Pi) SigninToken(_ context.Context, provider, token string) error {
	if provider == "" {
		return harness.Errorf(harness.KindInvalidParam, "Pi のトークン登録には provider の指定が必要です")
	}
	provider, err := harness.ValidateProvider(provider)
	if err != nil {
		return err
	}
	token, err = harness.ValidateToken(token)
	if err != nil {
		return err
	}
	if _, err := harness.ResolveBinary(p.Command); err != nil {
		return err
	}
	path, err := p.authPath()
	if err != nil {
		return err
	}
	p.authMu.Lock()
	defer p.authMu.Unlock()
	m, err := harness.ReadJSONObject(path)
	if err != nil {
		return err
	}
	entry, err := json.Marshal(map[string]string{"type": "api_key", "key": token})
	if err != nil {
		return harness.Errorf(harness.KindProtocol, "認証ファイルを書き出せません")
	}
	m[provider] = entry
	return harness.WriteJSONFile0600(path, m)
}

// Start は `pi --mode rpc` を起動し、get_state と prompt を送る。
func (p *Pi) Start(req harness.RunRequest) (*harness.Run, error) {
	bin, err := harness.ResolveBinary(p.Command)
	if err != nil {
		return nil, err
	}
	cmd := exec.Command(bin, append(buildRunArgs(req), p.ExtraArgs...)...)
	cmd.Dir = req.Cwd
	proc, err := harness.Start(cmd, harness.Pipes{Stdin: true, Stdout: true, Stderr: true})
	if err != nil {
		return nil, err
	}
	run, w := harness.NewRun()
	go drive(proc, req.Text, maxLineBytes, w)
	return run, nil
}

func (p *Pi) rpcTimeout() time.Duration {
	if p.RPCTimeout > 0 {
		return p.RPCTimeout
	}
	return defaultRPCTimeout
}

// authPath は auth.json の場所（PI_CODING_AGENT_DIR → ~/.pi/agent/auth.json）。
func (p *Pi) authPath() (string, error) {
	if p.AuthPath != "" {
		return p.AuthPath, nil
	}
	if dir := os.Getenv("PI_CODING_AGENT_DIR"); dir != "" {
		return filepath.Join(expandTilde(dir), "auth.json"), nil
	}
	home := os.Getenv("HOME")
	if home == "" {
		return "", harness.Errorf(harness.KindIO, "ホームディレクトリ（HOME）を特定できませんでした")
	}
	return filepath.Join(home, ".pi", "agent", "auth.json"), nil
}

func expandTilde(p string) string {
	home := os.Getenv("HOME")
	if home == "" {
		return p
	}
	if p == "~" {
		return home
	}
	if rest, ok := strings.CutPrefix(p, "~/"); ok {
		return filepath.Join(home, rest)
	}
	return p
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

// queryModels は `pi --mode rpc --no-session` を 1 回起動して get_available_models の応答行を取る。
func (p *Pi) queryModels(ctx context.Context) (string, error) {
	bin, err := harness.ResolveBinary(p.Command)
	if err != nil {
		return "", err
	}
	cmd := exec.Command(bin, append([]string{"--mode", "rpc", "--no-session"}, p.ExtraArgs...)...)
	proc, err := harness.Start(cmd, harness.Pipes{Stdin: true, Stdout: true, Stderr: true})
	if err != nil {
		return "", err
	}
	defer proc.Close()
	tail, tailDone := harness.DrainStderr(proc.Stderr)
	req, _ := json.Marshal(map[string]string{"id": rpcIDModels, "type": "get_available_models"})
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
			err = harness.Errorf(harness.KindProtocol, "get_available_models の応答がタイムアウトしました")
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
			matches := command == "get_available_models" && hasID && id == rpcIDModels
			parseErr := command == "parse" && !success && (!hasID || id == rpcIDModels)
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
func drive(proc *harness.Proc, text string, lineLimit int, w *harness.RunWriter) {
	defer proc.Close()
	parser := newParser()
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
		prompt, _ := json.Marshal(map[string]string{"id": rpcIDPrompt, "type": "prompt", "message": text})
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
