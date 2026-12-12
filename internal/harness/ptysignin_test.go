package harness

import (
	"context"
	"errors"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"
)

func script(body string) *exec.Cmd { return exec.Command("sh", "-c", body) }

func outcome(t *testing.T, p *Pending) SigninOutcome {
	t.Helper()
	select {
	case o := <-p.Done:
		return o
	case <-time.After(10 * time.Second):
		t.Fatal("no outcome")
		return SigninOutcome{}
	}
}

func kindOf(err error) Kind {
	var he *Error
	if errors.As(err, &he) {
		return he.Kind
	}
	return 0
}

func TestPTYSigninDeviceCode(t *testing.T) {
	p, err := StartPTYSignin(context.Background(), script(`[ -t 0 ] || exit 3
echo "Open https://example.com/device and enter code: ABCD-1234"; sleep 0.3`), 5*time.Second, "Test")
	if err != nil {
		t.Fatal(err)
	}
	if p.Response.AuthURL != "https://example.com/device" || p.Response.UserCode == nil || *p.Response.UserCode != "ABCD-1234" {
		t.Fatal(p.Response)
	}
	if p.Response.ExpiresIn != DefaultSigninExpiresIn || p.Code != nil {
		t.Fatal("device code flow takes no manual code")
	}
	if o := outcome(t, p); o.Kind != SigninCompleted {
		t.Fatal(o)
	}
}

func TestPTYSigninManualCode(t *testing.T) {
	body := `[ -t 0 ] || exit 3
printf 'Open this URL:\n  https://example.com/auth?x=1\nPaste the code: '
read c; [ "$c" = "abc#def" ] && exit 0; exit 1`
	for _, tc := range []struct {
		code string
		want OutcomeKind
	}{{"abc#def", SigninCompleted}, {"wrong#x", SigninFailed}} {
		p, err := StartPTYSignin(context.Background(), script(body), 5*time.Second, "Test")
		if err != nil {
			t.Fatal(err)
		}
		if p.Response.AuthURL != "https://example.com/auth?x=1" || p.Response.UserCode != nil || p.Code == nil {
			t.Fatal(p.Response)
		}
		if err := p.Code(context.Background(), tc.code); err != nil {
			t.Fatal(err)
		}
		o := outcome(t, p)
		if o.Kind != tc.want {
			t.Fatal(tc.code, o)
		}
		if o.Kind == SigninFailed && (strings.Contains(o.Msg, tc.code) || !strings.Contains(o.Msg, "Test")) {
			t.Fatal(o.Msg)
		}
	}
}

func TestPTYSigninCancelStopsGroup(t *testing.T) {
	shortGrace(t)
	pidFile := filepath.Join(t.TempDir(), "pid")
	ctx, cancel := context.WithCancel(context.Background())
	p, err := StartPTYSignin(ctx, script(`sleep 30 & echo $! > `+pidFile+`
echo "https://example.com/a"; wait`), 5*time.Second, "Test")
	if err != nil {
		t.Fatal(err)
	}
	child := waitPidFile(t, pidFile)
	cancel()
	if o := outcome(t, p); o.Kind != SigninCancelled {
		t.Fatal(o)
	}
	if err := syscall.Kill(child, 0); !errors.Is(err, syscall.ESRCH) {
		t.Fatal("child survived")
	}
}

func TestPTYSigninCancelWhileWaitingForURL(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	time.AfterFunc(100*time.Millisecond, cancel)
	start := time.Now()
	_, err := StartPTYSignin(ctx, script(`sleep 30`), 10*time.Second, "Test")
	if !errors.Is(err, context.Canceled) || time.Since(start) > 3*time.Second {
		t.Fatal(err, time.Since(start))
	}
}

func TestPTYSigninExpiry(t *testing.T) {
	p, err := StartPTYSignin(context.Background(), script(`echo "https://example.com/a"; echo "expires in 1 seconds"; sleep 30`), 5*time.Second, "Test")
	if err != nil {
		t.Fatal(err)
	}
	if p.Response.ExpiresIn != 1 {
		t.Fatal(p.Response.ExpiresIn)
	}
	if o := outcome(t, p); o.Kind != SigninExpired {
		t.Fatal(o)
	}
	_, err = StartPTYSignin(context.Background(), script(`echo "https://example.com/a"; echo "expires_in: 0"; sleep 30`), 5*time.Second, "Test")
	if kindOf(err) != KindSigninExpired {
		t.Fatal(err)
	}
}

func TestPTYSigninFailures(t *testing.T) {
	shortGrace(t)
	cases := []struct {
		body string
		want Kind
		msg  string
	}{
		{`echo "secret-token-xyz"; exit 1`, KindCommandFailed, "失敗"},
		{`echo nothing; exit 0`, KindProtocol, "取得できません"},
		{`echo "the code expired"; exit 1`, KindSigninExpired, "期限切れ"},
		{`sleep 30`, KindProtocol, "タイムアウト"},
		{`yes xxxxxxxxxxxxxxxxxxxxxxxxxxxxxx | head -c 80000; sleep 30`, KindProtocol, "上限"},
	}
	for _, c := range cases {
		_, err := StartPTYSignin(context.Background(), script(c.body), 700*time.Millisecond, "Test")
		if kindOf(err) != c.want || !strings.Contains(err.Error(), c.msg) || strings.Contains(err.Error(), "secret-token") {
			t.Errorf("%s: %v", c.body, err)
		}
	}
}

func TestPTYSigninAnswersGithubDomainPrompt(t *testing.T) {
	p, err := StartPTYSignin(context.Background(), script(`printf 'GitHub Enterprise URL/domain (blank for github.com): '; read d
[ -z "$d" ] || exit 4
echo "Open https://github.com/login/device and enter code: WXYZ-1234"; sleep 0.2`), 5*time.Second, "Test")
	if err != nil {
		t.Fatal(err)
	}
	if p.Response.UserCode == nil || *p.Response.UserCode != "WXYZ-1234" {
		t.Fatal(p.Response)
	}
	if o := outcome(t, p); o.Kind != SigninCompleted {
		t.Fatal(o)
	}
}
