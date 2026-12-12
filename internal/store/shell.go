package store

import (
	"context"
	"database/sql"
	"errors"
)

// AppendShellOutput はシェル出力を追記する。
//   - 末尾のチャンクに空きがあれば 64KB まで詰め、残りは 64KB ごとの新しいチャンクにする
//   - 160 チャンク（10MB）を超えたら古いチャンクから消す
//   - 同じトランザクションで output_bytes（累計）と output_truncated を更新する
func (s *Store) AppendShellOutput(ctx context.Context, sessionID string, seq uint64, data []byte) (ShellOutputStats, error) {
	var st ShellOutputStats
	err := s.writeTx(ctx, func(tx *sql.Tx) error {
		var prevBytes sql.NullInt64
		var prevTrunc sql.NullBool
		err := tx.QueryRowContext(ctx, `SELECT output_bytes, output_truncated FROM messages WHERE session_id = ? AND seq = ?`,
			sessionID, seq).Scan(&prevBytes, &prevTrunc)
		if errors.Is(err, sql.ErrNoRows) {
			return ErrNotFound
		}
		if err != nil {
			return err
		}

		type meta struct {
			no  uint64
			len int
		}
		var chunks []meta
		rows, err := tx.QueryContext(ctx, `SELECT chunk_no, length(data) FROM shell_chunks WHERE session_id = ? AND seq = ? ORDER BY chunk_no`, sessionID, seq)
		if err != nil {
			return err
		}
		for rows.Next() {
			var m meta
			if err := rows.Scan(&m.no, &m.len); err != nil {
				rows.Close()
				return err
			}
			chunks = append(chunks, m)
		}
		if err := errors.Join(rows.Err(), rows.Close()); err != nil {
			return err
		}

		rest := data
		if len(rest) > 0 && len(chunks) > 0 && chunks[len(chunks)-1].len < ShellChunkSize {
			last := &chunks[len(chunks)-1]
			take := min(ShellChunkSize-last.len, len(rest))
			// SQL の || は TEXT になるので、バイト列のまま Go でつなぐ
			var buf []byte
			if err := tx.QueryRowContext(ctx, `SELECT data FROM shell_chunks WHERE session_id = ? AND seq = ? AND chunk_no = ?`,
				sessionID, seq, last.no).Scan(&buf); err != nil {
				return err
			}
			if _, err := tx.ExecContext(ctx, `UPDATE shell_chunks SET data = ? WHERE session_id = ? AND seq = ? AND chunk_no = ?`,
				append(buf, rest[:take]...), sessionID, seq, last.no); err != nil {
				return err
			}
			last.len += take
			rest = rest[take:]
		}
		next := uint64(0)
		if len(chunks) > 0 {
			next = chunks[len(chunks)-1].no + 1
		}
		for len(rest) > 0 {
			take := min(ShellChunkSize, len(rest))
			if _, err := tx.ExecContext(ctx, `INSERT INTO shell_chunks (session_id, seq, chunk_no, data) VALUES (?, ?, ?, ?)`,
				sessionID, seq, next, rest[:take]); err != nil {
				return err
			}
			chunks = append(chunks, meta{next, take})
			next++
			rest = rest[take:]
		}

		if evict := len(chunks) - ShellMaxChunks; evict > 0 {
			if _, err := tx.ExecContext(ctx, `DELETE FROM shell_chunks WHERE session_id = ? AND seq = ? AND chunk_no <= ?`,
				sessionID, seq, chunks[evict-1].no); err != nil {
				return err
			}
			chunks = chunks[evict:]
			st.EvictedChunks = evict
		}

		for _, c := range chunks {
			st.RetainedBytes += uint64(c.len)
		}
		st.ChunkCount = len(chunks)
		st.TotalBytes = uint64(prevBytes.Int64) + uint64(len(data))
		st.Truncated = prevTrunc.Bool || st.EvictedChunks > 0
		_, err = tx.ExecContext(ctx, `UPDATE messages SET output_bytes = ?, output_truncated = ? WHERE session_id = ? AND seq = ?`,
			st.TotalBytes, st.Truncated, sessionID, seq)
		return err
	})
	return st, err
}

// ListShellChunks はメッセージのシェル出力のチャンクを番号の順で返す。
func (s *Store) ListShellChunks(ctx context.Context, sessionID string, seq uint64) ([]ShellChunk, error) {
	rows, err := s.r.QueryContext(ctx, `SELECT chunk_no, data FROM shell_chunks WHERE session_id = ? AND seq = ? ORDER BY chunk_no`, sessionID, seq)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []ShellChunk
	for rows.Next() {
		var c ShellChunk
		if err := rows.Scan(&c.ChunkNo, &c.Data); err != nil {
			return nil, err
		}
		out = append(out, c)
	}
	return out, rows.Err()
}

// ReadShellOutput は残っているシェル出力をつなげて返す。
func (s *Store) ReadShellOutput(ctx context.Context, sessionID string, seq uint64) ([]byte, error) {
	chunks, err := s.ListShellChunks(ctx, sessionID, seq)
	if err != nil {
		return nil, err
	}
	var out []byte
	for _, c := range chunks {
		out = append(out, c.Data...)
	}
	return out, nil
}

// ReadShellOutputPage は残っている出力の offset から最大 maxBytes を読み、続きがあるかを返す。
// offset の起点は、上限で古いチャンクを消した後の先頭。
func (s *Store) ReadShellOutputPage(ctx context.Context, sessionID string, seq uint64, offset, maxBytes int) ([]byte, bool, error) {
	if offset < 0 || maxBytes < 0 {
		return nil, false, ErrInvalid
	}
	page := []byte{}
	more := false
	err := s.readTx(ctx, func(tx *sql.Tx) error {
		rows, err := tx.QueryContext(ctx, `SELECT data FROM shell_chunks WHERE session_id = ? AND seq = ? ORDER BY chunk_no`, sessionID, seq)
		if err != nil {
			return err
		}
		defer rows.Close()
		for rows.Next() {
			var chunk []byte
			if err := rows.Scan(&chunk); err != nil {
				return err
			}
			if offset >= len(chunk) {
				offset -= len(chunk)
				continue
			}
			avail := chunk[offset:]
			take := min(maxBytes-len(page), len(avail))
			page = append(page, avail[:take]...)
			if take < len(avail) {
				more = true
				return nil
			}
			offset = 0
		}
		return rows.Err()
	})
	return page, more, err
}
