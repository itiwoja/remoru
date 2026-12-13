package store

import (
	"context"
	"database/sql"
	"errors"

	"github.com/itiwoja/remoru/internal/protocol"
)

const messageCols = "session_id, seq, role, kind, content, harness, model, effort, status, exit_code, output_bytes, output_truncated, created_at"

func scanMessage(row interface{ Scan(...any) error }) (Message, error) {
	var m Message
	var harness, model, effort sql.NullString
	var exitCode, outputBytes sql.NullInt64
	var truncated sql.NullBool
	if err := row.Scan(&m.SessionID, &m.Seq, &m.Role, &m.Kind, &m.Content, &harness, &model, &effort, &m.Status,
		&exitCode, &outputBytes, &truncated, &m.CreatedAt); err != nil {
		return Message{}, err
	}
	if harness.Valid {
		h := protocol.HarnessKind(harness.String)
		m.Harness = &h
	}
	if model.Valid {
		m.Model = &model.String
	}
	if effort.Valid {
		m.Effort = &effort.String
	}
	if exitCode.Valid {
		m.ExitCode = &exitCode.Int64
	}
	if outputBytes.Valid {
		b := uint64(outputBytes.Int64)
		m.OutputBytes = &b
	}
	if truncated.Valid {
		m.OutputTruncated = &truncated.Bool
	}
	return m, nil
}

// insertMessage は sessions.last_seq を 1 進め、その番号でメッセージを書く。
func insertMessage(ctx context.Context, tx *sql.Tx, sessionID string, msg NewMessage) (Message, error) {
	var seq uint64
	err := tx.QueryRowContext(ctx, `UPDATE sessions SET last_seq = last_seq + 1, last_activity_at = max(last_activity_at, ?)
		WHERE id = ? RETURNING last_seq`, msg.CreatedAt, sessionID).Scan(&seq)
	if errors.Is(err, sql.ErrNoRows) {
		return Message{}, ErrNotFound
	}
	if err != nil {
		return Message{}, err
	}
	var harness *string
	if msg.Harness != nil {
		h := string(*msg.Harness)
		harness = &h
	}
	// シェルは出力が来る前から 0 バイト・切り捨て無しとして持つ（hist の表示で区別しないため）
	var outBytes, outTrunc any
	if msg.Kind == protocol.HistKindShell {
		outBytes, outTrunc = 0, false
	}
	return scanMessage(tx.QueryRowContext(ctx, `INSERT INTO messages (session_id, seq, role, kind, content, harness, model, effort, status, exit_code, output_bytes, output_truncated, created_at)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING `+messageCols,
		sessionID, seq, msg.Role, msg.Kind, msg.Content, harness, msg.Model, msg.Effort, msg.Status, msg.ExitCode, outBytes, outTrunc, msg.CreatedAt))
}

// AppendMessage はメッセージを追加する。seq の採番と last_activity_at の更新を同じトランザクションで行う。
func (s *Store) AppendMessage(ctx context.Context, sessionID string, msg NewMessage) (Message, error) {
	var m Message
	err := s.writeTx(ctx, func(tx *sql.Tx) error {
		var err error
		m, err = insertMessage(ctx, tx, sessionID, msg)
		return err
	})
	return m, err
}

// RewindResult は巻き戻しの後に足した 2 件と、新しい世代番号。
type RewindResult struct {
	User, Assistant  Message
	RewindGeneration uint64
}

// RewindAndAppendChat は fromSeq 以降のメッセージを消し（パート・シェル出力は連鎖で消える）、
// harness_sessions を空にして世代を進め、新しい user・assistant を足す。すべて 1 トランザクション。
// last_seq は戻さない（消した分は欠番）。セッションか fromSeq のメッセージが無ければ ErrNotFound。
func (s *Store) RewindAndAppendChat(ctx context.Context, sessionID string, fromSeq uint64, user, assistant NewMessage) (RewindResult, error) {
	if fromSeq == 0 {
		return RewindResult{}, ErrInvalid
	}
	var out RewindResult
	err := s.writeTx(ctx, func(tx *sql.Tx) error {
		var one int
		switch err := tx.QueryRowContext(ctx, `SELECT 1 FROM messages WHERE session_id = ? AND seq = ?`, sessionID, fromSeq).Scan(&one); {
		case errors.Is(err, sql.ErrNoRows):
			return ErrNotFound
		case err != nil:
			return err
		}
		if _, err := tx.ExecContext(ctx, `DELETE FROM messages WHERE session_id = ? AND seq >= ?`, sessionID, fromSeq); err != nil {
			return err
		}
		if err := tx.QueryRowContext(ctx, `UPDATE sessions SET harness_sessions = '{}', rewind_generation = rewind_generation + 1
			WHERE id = ? RETURNING rewind_generation`, sessionID).Scan(&out.RewindGeneration); err != nil {
			return err
		}
		var err error
		if out.User, err = insertMessage(ctx, tx, sessionID, user); err != nil {
			return err
		}
		out.Assistant, err = insertMessage(ctx, tx, sessionID, assistant)
		return err
	})
	return out, err
}

// ClearConversation は履歴をすべて消し、ハーネス会話を初期化して世代を進める。
// last_seq は戻さない。セッションが無ければ ErrNotFound。
func (s *Store) ClearConversation(ctx context.Context, sessionID string) error {
	return s.writeTx(ctx, func(tx *sql.Tx) error {
		if _, err := tx.ExecContext(ctx, `DELETE FROM messages WHERE session_id = ?`, sessionID); err != nil {
			return err
		}
		res, err := tx.ExecContext(ctx, `UPDATE sessions SET harness_sessions = '{}', rewind_generation = rewind_generation + 1 WHERE id = ?`, sessionID)
		if err != nil {
			return err
		}
		n, err := res.RowsAffected()
		if err == nil && n == 0 {
			return ErrNotFound
		}
		return err
	})
}

// UpdateMessageStatus は status と、exitCode が nil でなければ exit_code だけを書き換える。
func (s *Store) UpdateMessageStatus(ctx context.Context, sessionID string, seq uint64, status protocol.HistStatus, exitCode *int64) (Message, error) {
	var m Message
	err := s.writeTx(ctx, func(tx *sql.Tx) error {
		var err error
		m, err = scanMessage(tx.QueryRowContext(ctx, `UPDATE messages SET status = ?, exit_code = coalesce(?, exit_code)
			WHERE session_id = ? AND seq = ? RETURNING `+messageCols, status, exitCode, sessionID, seq))
		if errors.Is(err, sql.ErrNoRows) {
			return ErrNotFound
		}
		return err
	})
	return m, err
}

// GetMessage はメッセージを 1 件読む。無ければ ErrNotFound。
func (s *Store) GetMessage(ctx context.Context, sessionID string, seq uint64) (Message, error) {
	m, err := scanMessage(s.r.QueryRowContext(ctx, `SELECT `+messageCols+` FROM messages WHERE session_id = ? AND seq = ?`, sessionID, seq))
	if errors.Is(err, sql.ErrNoRows) {
		return Message{}, ErrNotFound
	}
	return m, err
}

// ListMessagesLatest は新しい方から最大 limit 件を読む（hist.load）。
func (s *Store) ListMessagesLatest(ctx context.Context, sessionID string, limit int) (MessagePage, error) {
	return s.listMessagesDesc(ctx, `SELECT `+messageCols+` FROM messages WHERE session_id = ? ORDER BY seq DESC LIMIT ?`, limit, sessionID, limit+1)
}

// ListMessagesBefore は beforeSeq より前を新しい方から最大 limit 件読む（hist.more）。
func (s *Store) ListMessagesBefore(ctx context.Context, sessionID string, beforeSeq uint64, limit int) (MessagePage, error) {
	return s.listMessagesDesc(ctx, `SELECT `+messageCols+` FROM messages WHERE session_id = ? AND seq < ? ORDER BY seq DESC LIMIT ?`, limit, sessionID, beforeSeq, limit+1)
}

func (s *Store) listMessagesDesc(ctx context.Context, query string, limit int, args ...any) (MessagePage, error) {
	if limit < 0 {
		return MessagePage{}, ErrInvalid
	}
	rows, err := s.r.QueryContext(ctx, query, args...)
	if err != nil {
		return MessagePage{}, err
	}
	defer rows.Close()
	var desc []Message
	for rows.Next() {
		m, err := scanMessage(rows)
		if err != nil {
			return MessagePage{}, err
		}
		desc = append(desc, m)
	}
	if err := rows.Err(); err != nil {
		return MessagePage{}, err
	}
	page := MessagePage{HasMore: len(desc) > limit}
	if page.HasMore {
		desc = desc[:limit]
	}
	page.Messages = make([]Message, len(desc))
	for i, m := range desc {
		page.Messages[len(desc)-1-i] = m
	}
	if len(page.Messages) > 0 {
		oldest := page.Messages[0].Seq
		page.OldestSeq = &oldest
	}
	return page, nil
}

// RecoverRunningMessages は status が running のまま残ったメッセージを interrupted に直し、件数を返す。
func (s *Store) RecoverRunningMessages(ctx context.Context) (int64, error) {
	var n int64
	err := s.writeTx(ctx, func(tx *sql.Tx) error {
		res, err := tx.ExecContext(ctx, `UPDATE messages SET status = ? WHERE status = ?`, protocol.HistStatusInterrupted, protocol.HistStatusRunning)
		if err != nil {
			return err
		}
		n, err = res.RowsAffected()
		return err
	})
	return n, err
}
