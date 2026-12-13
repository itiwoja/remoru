package harness_test

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/itiwoja/remoru/host/internal/dispatch/dispatchtest"
	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

type fake struct{}

func (f *fake) Kind() protocol.HarnessKind { return protocol.HarnessKindPi }
func (f *fake) Models(context.Context) ([]protocol.AiModel, error) {
	d := "medium"
	return []protocol.AiModel{{ID: "google/x", Efforts: []string{"low", "medium"}, DefaultEffort: &d}}, nil
}
func (f *fake) Start(harness.RunRequest) (*harness.Run, error) { return nil, errors.New("unused") }

func setup(t *testing.T) (*harness.Service, *dispatchtest.Recorder) {
	dc, rec := dispatchtest.Setup(t)
	return harness.NewService(dc, &fake{}), rec
}

func call(t *testing.T, s *harness.Service, rec *dispatchtest.Recorder, typ string, data any) protocol.Envelope {
	t.Helper()
	req := dispatchtest.Req(typ, data)
	go s.Handle(context.Background(), req)
	var got protocol.Envelope
	rec.WaitFor(t, 5*time.Second, func([]protocol.Envelope) bool {
		var ok bool
		got, ok = rec.Reply(req.ID)
		return ok
	})
	return got
}

func errCode(e protocol.Envelope) protocol.ErrorCode {
	if e.Error == nil {
		return ""
	}
	return e.Error.Code
}

func TestModelsAndUnknownHarness(t *testing.T) {
	s, rec := setup(t)
	r := call(t, s, rec, "ai.models", protocol.AiModels{Harness: protocol.HarnessKindPi})
	if m := dispatchtest.Decode[protocol.AiModelsResponse](t, r); len(m.Models) != 1 || m.Models[0].ID != "google/x" {
		t.Fatal(m)
	}
	r = call(t, s, rec, "ai.models", protocol.AiModels{Harness: protocol.HarnessKind("opencode")})
	if errCode(r) != protocol.ErrorCodeHarnessUnavailable {
		t.Fatal(r)
	}
	if k := s.Kinds(); len(k) != 1 || k[0] != protocol.HarnessKindPi {
		t.Fatal(k)
	}
	// サインイン用のメッセージ種別は無い
	r = call(t, s, rec, "ai.signin.status", nil)
	if errCode(r) != protocol.ErrorCodeInvalidParam {
		t.Fatal(r)
	}
}
