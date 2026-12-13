package store

import (
	"context"
	"database/sql"
	"encoding/json/jsontext"
	"errors"
)

// currentJournalSeq は最後に振ったジャーナルの seq（無ければ 0）。AUTOINCREMENT の記録から読むので、
// 掃除して空になっても戻らない。
func currentJournalSeq(ctx context.Context, q interface {
	QueryRowContext(context.Context, string, ...any) *sql.Row
}) (uint64, error) {
	var seq uint64
	err := q.QueryRowContext(ctx, `SELECT seq FROM sqlite_sequence WHERE name = 'journal'`).Scan(&seq)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, nil
	}
	return seq, err
}

// CurrentJournalSeq は最後に振ったジャーナルの seq を返す。
func (s *Store) CurrentJournalSeq(ctx context.Context) (uint64, error) {
	return currentJournalSeq(ctx, s.r)
}

// AppendJournal はイベントをジャーナルに足す。
func (s *Store) AppendJournal(ctx context.Context, eventType string, data jsontext.Value, nowMs int64) (JournalEntry, error) {
	if len(data) == 0 {
		data = jsontext.Value("null")
	}
	e := JournalEntry{Type: eventType, Data: data, CreatedAt: nowMs}
	err := s.writeTx(ctx, func(tx *sql.Tx) error {
		return tx.QueryRowContext(ctx, `INSERT INTO journal (type, data, created_at) VALUES (?, ?, ?) RETURNING seq`,
			eventType, string(data), nowMs).Scan(&e.Seq)
	})
	return e, err
}

func scanJournal(rows *sql.Rows) ([]JournalEntry, error) {
	defer rows.Close()
	var out []JournalEntry
	for rows.Next() {
		var e JournalEntry
		var data string
		if err := rows.Scan(&e.Seq, &e.Type, &data, &e.CreatedAt); err != nil {
			return nil, err
		}
		e.Data = jsontext.Value(data)
		out = append(out, e)
	}
	return out, rows.Err()
}

// ListJournal は残っているジャーナルを seq の順で返す。
func (s *Store) ListJournal(ctx context.Context) ([]JournalEntry, error) {
	rows, err := s.r.QueryContext(ctx, `SELECT seq, type, data, created_at FROM journal ORDER BY seq`)
	if err != nil {
		return nil, err
	}
	return scanJournal(rows)
}

// ResyncJournal は lastSeq より後のイベントを返す（conn.resync）。
//   - lastSeq が今の seq と同じなら空
//   - lastSeq が今より大きい、または lastSeq+1 から今までに 1 件でも欠けがあれば TooOld
func (s *Store) ResyncJournal(ctx context.Context, lastSeq uint64) (Resync, error) {
	var out Resync
	err := s.readTx(ctx, func(tx *sql.Tx) error {
		cur, err := currentJournalSeq(ctx, tx)
		if err != nil {
			return err
		}
		out.CurrentSeq = cur
		if lastSeq == cur {
			return nil
		}
		var oldest sql.NullInt64
		if err := tx.QueryRowContext(ctx, `SELECT min(seq) FROM journal`).Scan(&oldest); err != nil {
			return err
		}
		if oldest.Valid {
			o := uint64(oldest.Int64)
			out.OldestAvailable = &o
		}
		if lastSeq > cur || !oldest.Valid || uint64(oldest.Int64) > lastSeq+1 {
			out.TooOld = true
			return nil
		}
		rows, err := tx.QueryContext(ctx, `SELECT seq, type, data, created_at FROM journal WHERE seq > ? ORDER BY seq`, lastSeq)
		if err != nil {
			return err
		}
		events, err := scanJournal(rows)
		if err != nil {
			return err
		}
		for i, e := range events {
			if e.Seq != lastSeq+1+uint64(i) {
				out.TooOld = true
				return nil
			}
		}
		if len(events) == 0 || events[len(events)-1].Seq != cur {
			out.TooOld = true
			return nil
		}
		out.Events = events
		return nil
	})
	return out, err
}

// PruneJournal は作られてから 7 日を過ぎたジャーナルを消し、件数を返す。
// 古い seq から順に見て、期限内のものに当たったら止める（途中に欠番を作らない）。
func (s *Store) PruneJournal(ctx context.Context, nowMs int64) (int64, error) {
	var n int64
	err := s.writeTx(ctx, func(tx *sql.Tx) error {
		// 期限内（または時計が戻って未来の時刻）の最小の seq より前だけを消す
		res, err := tx.ExecContext(ctx, `DELETE FROM journal WHERE seq < coalesce(
			(SELECT min(seq) FROM journal WHERE ? - created_at <= ?), (SELECT max(seq) + 1 FROM journal))`,
			nowMs, JournalRetentionMs)
		if err != nil {
			return err
		}
		n, err = res.RowsAffected()
		return err
	})
	return n, err
}
