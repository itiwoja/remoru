package harness

import (
	"context"
	"errors"
	"os"
	"os/exec"
	"slices"
	"strings"
	"syscall"
	"time"

	"github.com/creack/pty"

	"github.com/itiwoja/remoru/internal/protocol"
)

const (
	// 認証 URL を見つけたあと、続けて出るデバイスコードを待つ時間
	signinCodeFollowup = 80 * time.Millisecond
	// URL を探すために持つ出力の上限
	maxSigninCapture = 64 * 1024
	// 失敗の理由を見るために持つ出力の末尾
	maxSigninTail = 4 * 1024
	// 認証コードを PTY へ書く期限
	signinCodeWriteTimeout = 5 * time.Second
	// 有効期限の上限（出力の値が大きすぎても待ち続けない）
	maxSigninExpiry = 24 * time.Hour
)

// StartPTYSignin はログインの CLI を PTY の下で起動し、認証 URL（とデバイスコード）を読み取って返す。
// `pi auth login <provider> --no-browser` のように TTY が要る CLI 向け。
//
// URL が urlTimeout のうちに出なければ止めて KindProtocol を返す。ctx が終わったら止めて ctx.Err() を返す
// （返したあとは Pending.Done に SigninCancelled）。認証 URL や出力の本文はエラー文に入れない。
func StartPTYSignin(ctx context.Context, cmd *exec.Cmd, urlTimeout time.Duration, label string) (*Pending, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if cmd.Env == nil {
		cmd.Env = os.Environ()
	}
	if !slices.ContainsFunc(cmd.Env, func(e string) bool { return strings.HasPrefix(e, "TERM=") }) {
		cmd.Env = append(cmd.Env, "TERM=xterm-256color")
	}
	master, tty, err := pty.Open()
	if err != nil {
		return nil, &Error{Kind: KindSpawn, Err: err}
	}
	cmd.Stdin, cmd.Stdout, cmd.Stderr = tty, tty, tty
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true, Setctty: true, Ctty: 0}
	proc, err := Start(cmd, Pipes{})
	// 親が子の端を持ったままだと、子が終わっても EOF にならない
	tty.Close()
	if err != nil {
		master.Close()
		return nil, err
	}

	chunks := make(chan []byte, 64)
	stopForward := make(chan struct{})
	readerDone := make(chan struct{})
	tail := NewTailBuffer(maxSigninTail)
	go func() {
		defer close(readerDone)
		defer close(chunks)
		buf := make([]byte, 1024)
		forward := true
		for {
			n, err := master.Read(buf)
			if n > 0 {
				_, _ = tail.Write(buf[:n])
				if forward {
					select {
					case chunks <- slices.Clone(buf[:n]):
					case <-stopForward:
						forward = false
					}
				}
			}
			if err != nil {
				return
			}
		}
	}()
	stop := func() {
		proc.Terminate(AbortGrace)
		master.Close()
	}
	stopped := false
	stopForwarding := func() {
		if !stopped {
			stopped = true
			close(stopForward)
		}
	}
	defer stopForwarding()

	deadline := time.Now().Add(urlTimeout)
	var captured []byte
	total := 0
	var foundAt time.Time
	answeredGithub, overLimit := false, false
collect:
	for {
		next := deadline
		if !foundAt.IsZero() {
			if f := foundAt.Add(signinCodeFollowup); f.Before(deadline) {
				next = f
			}
		}
		wait := time.Until(next)
		if wait <= 0 {
			break
		}
		timer := time.NewTimer(wait)
		select {
		case <-ctx.Done():
			timer.Stop()
			stopForwarding()
			stop()
			return nil, ctx.Err()
		case <-timer.C:
			break collect
		case c, ok := <-chunks:
			timer.Stop()
			if !ok {
				break collect
			}
			total += len(c)
			if room := maxSigninCapture - len(captured); room > 0 {
				captured = append(captured, c[:min(room, len(c))]...)
			}
			text := string(captured)
			if !answeredGithub && foundAt.IsZero() && strings.Contains(StripANSI(text), "(blank for github.com)") {
				// Pi の github-copilot のログインは、既定のドメインを選ぶ空行を 1 回求める
				answeredGithub = true
				_ = writeTimeout(ctx, master, []byte("\n"), time.Second)
			}
			if foundAt.IsZero() {
				// URL のあとに改行が来てから確定する（読み込みの切れ目で URL が欠けないように）
				if u := ExtractAuthURL(text); u != "" && hasNewlineAfter(text, u) {
					if ExtractUserCode(text) != "" {
						break collect
					}
					foundAt = time.Now()
				}
			} else if ExtractUserCode(text) != "" {
				break collect
			}
			if total > maxSigninCapture {
				overLimit = foundAt.IsZero()
				break collect
			}
		}
	}
	stopForwarding()

	if overLimit {
		stop()
		return nil, Errorf(KindProtocol, "%s の認証出力が上限（%d バイト）を超えました", label, maxSigninCapture)
	}
	text := string(captured)
	authURL := ExtractAuthURL(text)
	if authURL == "" {
		if err := ctx.Err(); err != nil {
			stop()
			return nil, err
		}
		timeoutErr := Errorf(KindProtocol, "%s の認証 URL の取得がタイムアウトしました", label)
		wait := time.Until(deadline)
		if wait <= 0 {
			stop()
			return nil, timeoutErr
		}
		timer := time.NewTimer(wait)
		defer timer.Stop()
		select {
		case <-ctx.Done():
			stop()
			return nil, ctx.Err()
		case <-timer.C:
			stop()
			return nil, timeoutErr
		case <-proc.Exited():
			stop()
			if LooksExpired(text) {
				return nil, Errorf(KindSigninExpired, "%s の認証セッションが期限切れです", label)
			}
			if !proc.Success() {
				return nil, Errorf(KindCommandFailed, "%s のログインコマンドが失敗しました（%s）", label, proc.StatusText())
			}
			return nil, Errorf(KindProtocol, "%s の出力から認証 URL を取得できませんでした", label)
		}
	}
	expiresIn := uint64(DefaultSigninExpiresIn)
	if secs, ok := ExtractExpiresIn(text); ok {
		if secs == 0 {
			stop()
			return nil, Errorf(KindSigninExpired, "%s の認証 URL がすでに期限切れです", label)
		}
		expiresIn = secs
	}
	userCode := ExtractUserCode(text)
	if err := ctx.Err(); err != nil {
		stop()
		return nil, err
	}

	p := &Pending{Response: protocol.AiSigninBeginResponse{AuthURL: authURL, ExpiresIn: expiresIn}}
	if userCode != "" {
		p.Response.UserCode = &userCode
	} else {
		p.Code = func(ctx context.Context, code string) error {
			err := writeTimeout(ctx, master, []byte(code+"\n"), signinCodeWriteTimeout)
			if errors.Is(err, errWriteTimeout) {
				return Errorf(KindIO, "サインインプロセスへの認証コード送信がタイムアウトしました")
			}
			if err != nil {
				return Errorf(KindIO, "サインインプロセスへの認証コード送信に失敗しました")
			}
			return nil
		}
	}
	done := make(chan SigninOutcome, 1)
	p.Done = done
	expiry := time.Duration(min(expiresIn, uint64(maxSigninExpiry/time.Second))) * time.Second
	go func() {
		timer := time.NewTimer(expiry)
		defer timer.Stop()
		var out SigninOutcome
		select {
		case <-ctx.Done():
			stop()
			out = SigninOutcome{Kind: SigninCancelled}
		case <-timer.C:
			stop()
			out = SigninOutcome{Kind: SigninExpired}
		case <-proc.Exited():
			if GroupAlive(proc.Pgid()) {
				proc.Terminate(AbortGrace)
			}
			if proc.Success() {
				out = SigninOutcome{Kind: SigninCompleted}
				break
			}
			select {
			case <-readerDone:
			case <-time.After(200 * time.Millisecond):
			}
			if LooksExpired(tail.String()) {
				out = SigninOutcome{Kind: SigninExpired}
			} else {
				out = SigninOutcome{Kind: SigninFailed, Msg: label + " のサインインが失敗しました（" + proc.StatusText() + "）"}
			}
		}
		master.Close()
		done <- out
	}()
	return p, nil
}

var errWriteTimeout = errors.New("書き込みがタイムアウトしました")

// writeTimeout は f へ書く。timeout までに終わらなければ errWriteTimeout。
func writeTimeout(ctx context.Context, f *os.File, b []byte, timeout time.Duration) error {
	ch := make(chan error, 1)
	go func() {
		_, err := f.Write(b)
		ch <- err
	}()
	t := time.NewTimer(timeout)
	defer t.Stop()
	select {
	case err := <-ch:
		return err
	case <-t.C:
		return errWriteTimeout
	case <-ctx.Done():
		return ctx.Err()
	}
}

func hasNewlineAfter(text, needle string) bool {
	clean := StripANSI(text)
	pos := strings.Index(clean, needle)
	return pos >= 0 && strings.ContainsAny(clean[pos+len(needle):], "\r\n")
}
