package harness

import (
	"context"
	"errors"
	"os/exec"
	"testing"
	"time"

	"github.com/itiwoja/remoru/internal/protocol"
)

func TestCLILoginCancel(t *testing.T) {
	old := AbortGrace
	AbortGrace = 200 * time.Millisecond
	t.Cleanup(func() { AbortGrace = old })
	ctx, cancel := context.WithCancel(context.Background())
	var steps []protocol.AiLoginStep
	errc := make(chan error, 1)
	go func() {
		errc <- CLILogin{Cmd: exec.Command("sh", "-c", "echo 'visit:'; echo 'https://example.com/a?b=1'; sleep 30")}.Run(ctx, LoginIO{
			Step: func(s protocol.AiLoginStep) {
				steps = append(steps, s)
				if s.Kind == protocol.AiLoginStepPrompt {
					cancel()
				}
			},
		})
	}()
	select {
	case err := <-errc:
		if !errors.Is(err, context.Canceled) || len(steps) != 2 || steps[0].URL != "https://example.com/a?b=1" {
			t.Fatal(err, steps)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("取り消しで終わりません")
	}
}

func TestCLILoginExitsWithoutURL(t *testing.T) {
	err := CLILogin{Cmd: exec.Command("sh", "-c", "echo 'Error: no network' >&2; exit 2")}.Run(context.Background(), LoginIO{Step: func(protocol.AiLoginStep) {}})
	if he := AsError(err); he.Kind != KindCommandFailed || he.Msg != "no network" {
		t.Fatal(err)
	}
}
