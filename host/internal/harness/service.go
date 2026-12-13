package harness

import (
	"context"
	"errors"
	"os"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

// Service は `ai.models` / `ai.commands` を処理する。
type Service struct {
	dc        *dispatch.Context
	harnesses []Harness
}

// NewService は Service を作る。
func NewService(dc *dispatch.Context, harnesses ...Harness) *Service {
	return &Service{dc: dc, harnesses: harnesses}
}

// Kinds は使えるハーネスの種類（`conn.welcome` の `capabilities`）。
func (s *Service) Kinds() []protocol.HarnessKind {
	out := make([]protocol.HarnessKind, 0, len(s.harnesses))
	for _, h := range s.harnesses {
		out = append(out, h.Kind())
	}
	return out
}

// Get は種類からハーネスを探す。
func (s *Service) Get(kind protocol.HarnessKind) Harness {
	for _, h := range s.harnesses {
		if h.Kind() == kind {
			return h
		}
	}
	return nil
}

// Handle は `ai.*` のリクエストを処理する。
func (s *Service) Handle(ctx context.Context, req protocol.Envelope) {
	switch req.Type {
	case "ai.models":
		s.models(ctx, req)
	case "ai.commands":
		s.commands(ctx, req)
	default:
		s.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "未対応のメッセージ種別です: "+req.Type, nil)
	}
}

func (s *Service) harness(req protocol.Envelope, kind protocol.HarnessKind) Harness {
	h := s.Get(kind)
	if h == nil {
		s.dc.ReplyError(req, protocol.ErrorCodeHarnessUnavailable, "指定されたハーネスは利用できません", nil)
	}
	return h
}

func (s *Service) commands(ctx context.Context, req protocol.Envelope) {
	var p protocol.AiCommands
	if !s.dc.Decode(req, &p) {
		return
	}
	// コマンドはワークツリーごとに違う（プロジェクトの拡張・テンプレート・スキル）ため
	// セッションから作業ディレクトリとハーネスを引く
	sess, err := s.dc.Store.GetSession(ctx, p.SessionID)
	if errors.Is(err, store.ErrNotFound) {
		s.dc.ReplyError(req, protocol.ErrorCodeNotFound, "指定されたセッションが見つかりません", nil)
		return
	} else if err != nil {
		s.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
		return
	}
	repo, err := s.dc.Store.GetRepo(ctx, sess.RepoID)
	if errors.Is(err, store.ErrNotFound) {
		s.dc.ReplyError(req, protocol.ErrorCodeNotFound, "指定されたリポジトリが見つかりません", nil)
		return
	} else if err != nil {
		s.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
		return
	}
	h := s.harness(req, repo.DefaultHarness)
	if h == nil {
		return
	}
	if fi, err := os.Stat(sess.WorktreePath); err != nil || !fi.IsDir() {
		s.dc.ReplyError(req, protocol.ErrorCodeNotFound, "ワークツリーのディレクトリが存在しません", nil)
		return
	}
	commands, err := h.Commands(ctx, sess.WorktreePath)
	if err != nil {
		he := AsError(err)
		s.dc.ReplyError(req, he.Code(), he.Error(), nil)
		return
	}
	if commands == nil {
		commands = []protocol.AiCommand{}
	}
	s.dc.ReplyOK(req, protocol.AiCommandsResponse{Commands: commands})
}

func (s *Service) models(ctx context.Context, req protocol.Envelope) {
	var p protocol.AiModels
	if !s.dc.Decode(req, &p) {
		return
	}
	h := s.harness(req, p.Harness)
	if h == nil {
		return
	}
	models, err := h.Models(ctx)
	if err != nil {
		he := AsError(err)
		s.dc.ReplyError(req, he.Code(), he.Error(), nil)
		return
	}
	s.dc.ReplyOK(req, protocol.AiModelsResponse{Models: models})
}
