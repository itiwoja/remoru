package store

import (
	"context"
	"database/sql"
	"encoding/json/v2"
	"errors"
	"fmt"

	"github.com/itiwoja/remoru/internal/protocol"
)

// パートの data 列。kind は別の列に持つ。読むとき足りないフィールドは既定値で埋める。
type textData struct {
	Text string `json:"text"`
}

type toolData struct {
	ToolID  string             `json:"toolId"`
	Name    string             `json:"name"`
	Summary string             `json:"summary"`
	State   protocol.ToolState `json:"state,omitzero"`
}

type fileEditData struct {
	Path    string `json:"path"`
	Added   uint64 `json:"added"`
	Removed uint64 `json:"removed"`
}

type compactionData struct {
	Reason       protocol.CompactionReason `json:"reason"`
	Summary      string                    `json:"summary"`
	TokensBefore *uint64                   `json:"tokensBefore"`
	TokensAfter  *uint64                   `json:"tokensAfter"`
}

func encodePart(p protocol.Part) (string, error) {
	var v any
	switch p.Kind {
	case protocol.PartKindText:
		v = textData{p.Text}
	case protocol.PartKindTool:
		v = toolData{p.ToolID, p.Name, p.Summary, p.State}
	case protocol.PartKindFileEdit:
		v = fileEditData{p.Path, p.Added, p.Removed}
	case protocol.PartKindCompaction:
		v = compactionData{p.Reason, p.Summary, p.TokensBefore, p.TokensAfter}
	default:
		return "", fmt.Errorf("%w: part kind %q", ErrInvalid, p.Kind)
	}
	b, err := json.Marshal(v)
	return string(b), err
}

func decodePart(kind protocol.PartKind, data string) (protocol.Part, error) {
	b := []byte(data)
	switch kind {
	case protocol.PartKindText:
		var v textData
		err := json.Unmarshal(b, &v)
		return protocol.Part{Kind: kind, Text: v.Text}, err
	case protocol.PartKindTool:
		var v toolData
		err := json.Unmarshal(b, &v)
		if v.State == "" {
			v.State = protocol.ToolStateDone // 04：欠けていたら done として読む
		}
		return protocol.Part{Kind: kind, ToolID: v.ToolID, Name: v.Name, Summary: v.Summary, State: v.State}, err
	case protocol.PartKindFileEdit:
		var v fileEditData
		err := json.Unmarshal(b, &v)
		return protocol.Part{Kind: kind, Path: v.Path, Added: v.Added, Removed: v.Removed}, err
	case protocol.PartKindCompaction:
		var v compactionData
		err := json.Unmarshal(b, &v)
		if v.Reason == "" {
			v.Reason = protocol.CompactionManual
		}
		return protocol.Part{Kind: kind, Reason: v.Reason, Summary: v.Summary, TokensBefore: v.TokensBefore, TokensAfter: v.TokensAfter}, err
	}
	return protocol.Part{}, fmt.Errorf("store: unknown part kind %q", kind)
}

// 親のメッセージが無ければ ErrNotFound にする（外部キーの違反をそのまま返さない）。
func requireMessage(ctx context.Context, tx *sql.Tx, sessionID string, seq uint64) error {
	var one int
	err := tx.QueryRowContext(ctx, `SELECT 1 FROM messages WHERE session_id = ? AND seq = ?`, sessionID, seq).Scan(&one)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrNotFound
	}
	return err
}

// AppendPart はパートを末尾に足し、振った part_no（0 から）を返す。
func (s *Store) AppendPart(ctx context.Context, sessionID string, seq uint64, p protocol.Part) (uint64, error) {
	data, err := encodePart(p)
	if err != nil {
		return 0, err
	}
	var no uint64
	err = s.writeTx(ctx, func(tx *sql.Tx) error {
		if err := requireMessage(ctx, tx, sessionID, seq); err != nil {
			return err
		}
		return tx.QueryRowContext(ctx, `INSERT INTO parts (session_id, seq, part_no, kind, data)
			VALUES (?1, ?2, (SELECT coalesce(max(part_no) + 1, 0) FROM parts WHERE session_id = ?1 AND seq = ?2), ?3, ?4)
			RETURNING part_no`, sessionID, seq, p.Kind, data).Scan(&no)
	})
	return no, err
}

// PutPart は番号を指定してパートを書く（tool の state を変えるときの上書き）。
func (s *Store) PutPart(ctx context.Context, sessionID string, seq, partNo uint64, p protocol.Part) error {
	data, err := encodePart(p)
	if err != nil {
		return err
	}
	return s.writeTx(ctx, func(tx *sql.Tx) error {
		if err := requireMessage(ctx, tx, sessionID, seq); err != nil {
			return err
		}
		_, err := tx.ExecContext(ctx, `INSERT INTO parts (session_id, seq, part_no, kind, data) VALUES (?, ?, ?, ?, ?)
			ON CONFLICT (session_id, seq, part_no) DO UPDATE SET kind = excluded.kind, data = excluded.data`,
			sessionID, seq, partNo, p.Kind, data)
		return err
	})
}

// ListParts はメッセージのパートを part_no の順で返す。
func (s *Store) ListParts(ctx context.Context, sessionID string, seq uint64) ([]PartEntry, error) {
	rows, err := s.r.QueryContext(ctx, `SELECT part_no, kind, data FROM parts WHERE session_id = ? AND seq = ? ORDER BY part_no`, sessionID, seq)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []PartEntry
	for rows.Next() {
		var e PartEntry
		var kind protocol.PartKind
		var data string
		if err := rows.Scan(&e.PartNo, &kind, &data); err != nil {
			return nil, err
		}
		if e.Part, err = decodePart(kind, data); err != nil {
			return nil, fmt.Errorf("store: part %s/%d/%d: %w", sessionID, seq, e.PartNo, err)
		}
		out = append(out, e)
	}
	return out, rows.Err()
}
