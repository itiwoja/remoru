package session

import (
	"context"
	"encoding/json/v2"
	"errors"
	"math"
	"time"
	"unicode/utf8"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

const (
	// histPageLimit は hist.load の件数と hist.more の最大件数。
	histPageLimit = store.DefaultMessagePageLimit
	// histPageJSONBytes は応答の data を JSON にした大きさの上限（エンベロープは含まない）。
	histPageJSONBytes = 8 << 20
	// histPreviewChars は大きすぎる 1 件を表示用に縮めるときの文字数。
	histPreviewChars  = 4096
	histPreviewNotice = "[表示用プレビュー: 履歴が大きいため一部を省略しています。元の履歴は保存されています / Preview only: oversized history omitted; original retained]"
)

// Hist は hist.load / hist.more を処理する。
type Hist struct {
	dc *dispatch.Context
	// pageBytes は 1 ページの上限（テストで小さくする）。
	pageBytes int
}

// NewHist は Hist を作る。
func NewHist(dc *dispatch.Context) *Hist { return &Hist{dc: dc, pageBytes: histPageJSONBytes} }

// Handle は hist.* を処理する。
func (h *Hist) Handle(ctx context.Context, req protocol.Envelope) {
	switch req.Type {
	case "hist.load":
		var p protocol.HistLoad
		if !h.dc.Decode(req, &p) {
			return
		}
		h.reply(req, func() (protocol.HistLoadResponse, error) {
			if err := h.ensureSession(ctx, p.SessionID); err != nil {
				return protocol.HistLoadResponse{}, err
			}
			page, err := h.dc.Store.ListMessagesLatest(ctx, p.SessionID, histPageLimit)
			if err != nil {
				return protocol.HistLoadResponse{}, err
			}
			return h.build(ctx, p.SessionID, page)
		})
	case "hist.more":
		var p protocol.HistMore
		if !h.dc.Decode(req, &p) {
			return
		}
		if p.Limit == 0 {
			h.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "limit は 1 以上を指定してください", nil)
			return
		}
		h.reply(req, func() (protocol.HistLoadResponse, error) {
			if err := h.ensureSession(ctx, p.SessionID); err != nil {
				return protocol.HistLoadResponse{}, err
			}
			page, err := h.dc.Store.ListMessagesBefore(ctx, p.SessionID, p.BeforeSeq, int(min(p.Limit, histPageLimit)))
			if err != nil {
				return protocol.HistLoadResponse{}, err
			}
			return h.build(ctx, p.SessionID, page)
		})
	default:
		h.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "未対応のメッセージ種別です: "+req.Type, nil)
	}
}

// histError はクライアントへそのまま返すエラー。
type histError struct {
	code protocol.ErrorCode
	msg  string
}

func (e *histError) Error() string { return e.msg }

func (h *Hist) reply(req protocol.Envelope, f func() (protocol.HistLoadResponse, error)) {
	resp, err := f()
	var he *histError
	switch {
	case err == nil:
		h.dc.ReplyOK(req, resp)
	case errors.As(err, &he):
		h.dc.ReplyError(req, he.code, he.msg, nil)
	case errors.Is(err, store.ErrNotFound):
		h.dc.ReplyError(req, protocol.ErrorCodeNotFound, err.Error(), nil)
	case errors.Is(err, store.ErrInvalid):
		h.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, err.Error(), nil)
	default:
		h.dc.ReplyError(req, protocol.ErrorCodeInternal, err.Error(), nil)
	}
}

func (h *Hist) ensureSession(ctx context.Context, sessionID string) error {
	if _, err := h.dc.Store.GetSession(ctx, sessionID); errors.Is(err, store.ErrNotFound) {
		return &histError{protocol.ErrorCodeNotFound, "セッションが見つかりません: " + sessionID}
	} else if err != nil {
		return err
	}
	return nil
}

// build はページを新しい順に並べ、JSON の大きさが上限に収まるところで区切る。
func (h *Hist) build(ctx context.Context, sessionID string, page store.MessagePage) (protocol.HistLoadResponse, error) {
	// oldestSeq が最も長い数になり hasMore が false の、空の応答の大きさから数える
	maxSeq := uint64(math.MaxUint64)
	empty, err := json.Marshal(protocol.HistLoadResponse{OldestSeq: &maxSeq})
	if err != nil {
		return protocol.HistLoadResponse{}, err
	}
	used := len(empty)
	resp := protocol.HistLoadResponse{Messages: []protocol.HistMessage{}, HasMore: page.HasMore}
	// ストアは古い順。新しい方から詰め、入らなければ古い方を次のページに残す
	for i := len(page.Messages) - 1; i >= 0; i-- {
		m, err := h.toHistMessage(ctx, sessionID, page.Messages[i])
		if err != nil {
			return protocol.HistLoadResponse{}, err
		}
		b, err := json.Marshal(m)
		if err != nil {
			return protocol.HistLoadResponse{}, err
		}
		// 1 件だけでも入らなければ、保存したものは変えずに表示用のプレビューにする
		if len(b)+len(empty) > h.pageBytes {
			makePreview(&m)
			if b, err = json.Marshal(m); err != nil {
				return protocol.HistLoadResponse{}, err
			}
		}
		extra := len(b)
		if len(resp.Messages) > 0 {
			extra++ // 区切りのカンマ
		}
		if used+extra > h.pageBytes {
			if len(resp.Messages) == 0 {
				return protocol.HistLoadResponse{}, &histError{protocol.ErrorCodeInternal, "履歴のプレビューがページの上限を超えています"}
			}
			resp.HasMore = true
			break
		}
		used += extra
		resp.Messages = append(resp.Messages, m)
	}
	if n := len(resp.Messages); n > 0 {
		oldest := resp.Messages[n-1].Seq
		resp.OldestSeq = &oldest
	}
	return resp, nil
}

func (h *Hist) toHistMessage(ctx context.Context, sessionID string, m store.Message) (protocol.HistMessage, error) {
	out := protocol.HistMessage{
		Seq: m.Seq, Role: m.Role, Kind: m.Kind, Content: m.Content,
		Harness: m.Harness, Model: m.Model, Effort: m.Effort, Status: m.Status,
		ExitCode: m.ExitCode, OutputBytes: m.OutputBytes, OutputTruncated: m.OutputTruncated,
		CreatedAt: formatTime(m.CreatedAt),
	}
	// parts は assistant の chat と compact だけに付ける
	if m.Role == protocol.HistRoleAssistant && (m.Kind == protocol.HistKindChat || m.Kind == protocol.HistKindCompact) {
		entries, err := h.dc.Store.ListParts(ctx, sessionID, m.Seq)
		if err != nil {
			return protocol.HistMessage{}, err
		}
		out.Parts = make(protocol.PartList, 0, len(entries))
		for _, e := range entries {
			out.Parts = append(out.Parts, e.Part)
		}
	}
	return out, nil
}

// makePreview は大きすぎる 1 件を、省いたことが分かる形に縮める。
// 古いクライアントでも分かるよう、content と assistant の本文の両方に断りを入れる。
func makePreview(m *protocol.HistMessage) {
	m.Content = histPreviewNotice + "\n" + headRunes(m.Content, histPreviewChars)
	if m.Parts != nil {
		var text []byte
		remaining := histPreviewChars
		for _, p := range m.Parts {
			if p.Kind != protocol.PartKindText || remaining == 0 {
				continue
			}
			s := headRunes(p.Text, remaining)
			remaining -= utf8.RuneCountInString(s)
			text = append(text, s...)
		}
		m.Parts = protocol.PartList{{Kind: protocol.PartKindText, Text: histPreviewNotice + "\n" + string(text)}}
	}
	// 長さに上限のない付帯情報も省く
	m.Model, m.Effort = nil, nil
}

func headRunes(s string, n int) string {
	i := 0
	for pos := range s {
		if i == n {
			return s[:pos]
		}
		i++
	}
	return s
}

// formatTime は UNIX ミリ秒を ISO 8601（UTC）にする。ミリ秒が 0 なら秒までにする。
func formatTime(ms int64) string {
	t := time.UnixMilli(ms).UTC()
	if ms%1000 == 0 {
		return t.Format("2006-01-02T15:04:05Z")
	}
	return t.Format("2006-01-02T15:04:05.000Z")
}
