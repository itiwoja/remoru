package harness

import (
	"context"
	"io"
	"net/url"
	"os/exec"
	"regexp"
	"strings"
	"sync"
	"time"

	"github.com/itiwoja/remoru/internal/protocol"
)

// CLI でのアカウントのログイン（docs/design/01_requirements.md「AI の認証」）。
//
// Claude Code（`claude auth login`）と Antigravity（`agy login --no-browser`）は、
// ログインのページの URL を出し、ブラウザで得たコードを標準入力で受け取る。
// その URL を画面へ中継し、画面で貼ったコードを標準入力へ書く。トークンはハーネスが保存し、remoru は読まない。

// CLILoginPromptID はコードを求める入力の ID。
const CLILoginPromptID = "code"

const (
	// 出力の末尾を覚えておく長さ（失敗の理由を取る）
	cliLoginTailBytes = 16 * 1024
	// 終わったあとに出力の読み残しを待つ時間
	cliLoginDrainWait = 2 * time.Second
)

var (
	cliLoginURLPattern = regexp.MustCompile(`https?://[^\s"'<>]+`)
	ansiPattern        = regexp.MustCompile("\x1b\\[[0-9;?]*[A-Za-z]")
)

// CLILogin は 1 回の CLI でのログイン。
type CLILogin struct {
	// 起動するコマンド（Dir・Env も設定しておく）
	Cmd *exec.Cmd
	// URL に添える案内（ハーネスの文言）
	Instructions string
	// コードを求める文（ハーネスの文言）
	PromptMessage string
	Placeholder   string
	// 失敗の理由の行から外す、CLI の入力の促し（`Paste code here if prompted >` など）
	PromptEchoes []string
}

// Run はログインを動かし、CLI が終わるまで待つ。終了コード 0 なら nil。
// ctx が終わったら CLI を止めて ctx.Err() を返す。
func (c CLILogin) Run(ctx context.Context, lio LoginIO) error {
	proc, err := Start(c.Cmd, Pipes{Stdin: true, Stdout: true, Stderr: true})
	if err != nil {
		return err
	}
	defer proc.Close()

	// 標準出力と標準エラーを 1 つの流れにして読む（どちらに URL・失敗の理由が出るかは CLI による）
	chunks := make(chan string, 16)
	quit := make(chan struct{})
	defer close(quit)
	var wg sync.WaitGroup
	for _, r := range []io.Reader{proc.Stdout, proc.Stderr} {
		wg.Add(1)
		go func() {
			defer wg.Done()
			buf := make([]byte, 4096)
			for {
				n, err := r.Read(buf)
				if n > 0 {
					select {
					case chunks <- string(buf[:n]):
					case <-quit:
						return
					}
				}
				if err != nil {
					return
				}
			}
		}()
	}
	outDone := make(chan struct{})
	go func() {
		wg.Wait()
		close(outDone)
	}()

	var pending, tail strings.Builder
	urlSent := false
	feed := func(s string) {
		s = ansiPattern.ReplaceAllString(strings.ReplaceAll(s, "\r", ""), "")
		tail.WriteString(s)
		if tail.Len() > cliLoginTailBytes {
			t := tail.String()
			tail.Reset()
			tail.WriteString(t[len(t)-cliLoginTailBytes/2:])
		}
		if urlSent {
			return
		}
		pending.WriteString(s)
		text := pending.String()
		i := strings.LastIndexByte(text, '\n')
		if i < 0 {
			return
		}
		// URL は行が終わってから探す（途中で切れた URL を送らない）
		complete := text[:i]
		pending.Reset()
		pending.WriteString(text[i+1:])
		for _, m := range cliLoginURLPattern.FindAllString(complete, -1) {
			u, err := url.Parse(m)
			if err != nil || (u.Scheme != "http" && u.Scheme != "https") || u.Host == "" {
				continue
			}
			urlSent = true
			lio.Step(protocol.AiLoginStep{Kind: protocol.AiLoginStepURL, URL: u.String(), Instructions: c.Instructions})
			lio.Step(protocol.AiLoginStep{
				Kind: protocol.AiLoginStepPrompt, PromptID: CLILoginPromptID, Input: protocol.AiLoginInputText,
				Message: c.PromptMessage, Placeholder: c.Placeholder,
			})
			return
		}
	}

	finish := func() error { return c.finish(proc, chunks, outDone, feed, tail.String) }
	answered := false
	for {
		select {
		case <-ctx.Done():
			proc.Stdin.Close()
			proc.Terminate(AbortGrace)
			return ctx.Err()
		case s := <-chunks:
			feed(s)
		case a := <-lio.Answers:
			if a.PromptID != CLILoginPromptID || answered || !urlSent {
				continue
			}
			answered = true
			if WriteLine(proc.Stdin, []byte(strings.TrimSpace(a.Value))) != nil {
				continue
			}
		case <-outDone:
			return finish()
		case <-proc.Exited():
			return finish()
		}
	}
}

// finish は CLI の終わりを待ち、出力の読み残しを読んでから結果を返す。
func (c CLILogin) finish(proc *Proc, chunks <-chan string, outDone <-chan struct{}, feed func(string), tail func() string) error {
	proc.Stdin.Close()
	exited := proc.Shutdown(cliLoginDrainWait)
	timer := time.NewTimer(cliLoginDrainWait)
	defer timer.Stop()
	for waiting := true; waiting; {
		select {
		case s := <-chunks:
			feed(s)
		case <-outDone:
			waiting = false
		case <-timer.C:
			waiting = false
		}
	}
	for drained := false; !drained; {
		select {
		case s := <-chunks:
			feed(s)
		default:
			drained = true
		}
	}
	if exited && proc.Success() {
		return nil
	}
	reason := c.failureLine(tail())
	if reason == "" {
		reason = proc.StatusText()
	}
	return &Error{Kind: KindCommandFailed, Msg: reason}
}

// failureLine は出力の最後の空でない行を、CLI の入力の促しと「Error:」を外して返す。
func (c CLILogin) failureLine(out string) string {
	lines := strings.Split(out, "\n")
	for i := len(lines) - 1; i >= 0; i-- {
		line := strings.TrimSpace(lines[i])
		for _, p := range c.PromptEchoes {
			if after, ok := strings.CutPrefix(line, p); ok {
				line = strings.TrimSpace(after)
			}
		}
		line = strings.TrimSpace(strings.TrimPrefix(line, "Error:"))
		if line == "" {
			continue
		}
		return TruncateChars(line, 500)
	}
	return ""
}
