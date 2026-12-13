package store

// docs/design/03_architecture.md「CLI」の dump / verify / export。どれも 1 つの読み取りトランザクションで読む。

import (
	"bufio"
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/itiwoja/remoru/host/internal/utf8stream"
	"github.com/itiwoja/remoru/internal/protocol"
)

// VacuumInto は DB の一貫した写しを dest に書く（`VACUUM INTO`）。dest は無いか空のファイルであること。
// 無いファイル・空でないファイルの扱いは SQLite に任せず、呼ぶ側が先に空のファイルを作っておく。
func (s *Store) VacuumInto(ctx context.Context, dest string) error {
	_, err := s.r.ExecContext(ctx, `VACUUM INTO ?`, dest)
	return err
}

// Verify は DB の整合性を調べ、問題を 1 件 1 行の文で返す（問題が無ければ空）。
//   - `PRAGMA integrity_check`
//   - 参照切れ（行を名指しする照合と `PRAGMA foreign_key_check`）、`last_seq` を超える `seq`
//   - JSON の列が壊れていないか（`json_valid`）
//   - シェル出力のチャンクの番号・大きさと `output_bytes`・`output_truncated` が合うか
func (s *Store) Verify(ctx context.Context) ([]string, error) {
	var problems []string
	err := s.readTx(ctx, func(tx *sql.Tx) error {
		add := func(format string, a ...any) { problems = append(problems, fmt.Sprintf(format, a...)) }
		// 1 列の文字列を返す問い合わせの行ごとに add する
		each := func(query string, fn func(row []any)) error {
			rows, err := tx.QueryContext(ctx, query)
			if err != nil {
				return err
			}
			defer rows.Close()
			cols, err := rows.Columns()
			if err != nil {
				return err
			}
			for rows.Next() {
				vals := make([]any, len(cols))
				ptrs := make([]any, len(cols))
				for i := range vals {
					ptrs[i] = &vals[i]
				}
				if err := rows.Scan(ptrs...); err != nil {
					return err
				}
				fn(vals)
			}
			return rows.Err()
		}

		if err := each(`PRAGMA integrity_check`, func(r []any) {
			if msg := fmt.Sprint(r[0]); msg != "ok" {
				add("integrity_check: %s", msg)
			}
		}); err != nil {
			return err
		}

		// 参照切れ。表と親の組ごとに、名指しで出したものは foreign_key_check では重ねて出さない
		named := map[[2]string]bool{}
		refs := []struct {
			table, parent, query string
			name                 func([]any) string
		}{
			{"sessions", "repos", `SELECT s.id FROM sessions s WHERE NOT EXISTS (SELECT 1 FROM repos r WHERE r.id = s.repo_id)`,
				func(r []any) string { return fmt.Sprintf("sessions/%v", r[0]) }},
			{"messages", "sessions", `SELECT m.session_id, m.seq FROM messages m WHERE NOT EXISTS (SELECT 1 FROM sessions s WHERE s.id = m.session_id)`,
				func(r []any) string { return fmt.Sprintf("messages/%v/%v", r[0], r[1]) }},
			{"parts", "messages", `SELECT p.session_id, p.seq, p.part_no FROM parts p WHERE NOT EXISTS (SELECT 1 FROM messages m WHERE m.session_id = p.session_id AND m.seq = p.seq)`,
				func(r []any) string { return fmt.Sprintf("parts/%v/%v/%v", r[0], r[1], r[2]) }},
			{"shell_chunks", "messages", `SELECT c.session_id, c.seq, c.chunk_no FROM shell_chunks c WHERE NOT EXISTS (SELECT 1 FROM messages m WHERE m.session_id = c.session_id AND m.seq = c.seq)`,
				func(r []any) string { return fmt.Sprintf("shell_chunks/%v/%v/%v", r[0], r[1], r[2]) }},
		}
		for _, ref := range refs {
			named[[2]string{ref.table, ref.parent}] = true
			if err := each(ref.query, func(r []any) { add("%s: %s がありません", ref.name(r), ref.parent) }); err != nil {
				return err
			}
		}
		if err := each(`PRAGMA foreign_key_check`, func(r []any) {
			table, parent := fmt.Sprint(r[0]), fmt.Sprint(r[2])
			if named[[2]string{table, parent}] {
				return
			}
			if r[1] == nil {
				add("%s: %s への参照が切れています", table, parent)
			} else {
				add("%s/%v: %s がありません", table, r[1], parent)
			}
		}); err != nil {
			return err
		}
		if err := each(`SELECT m.session_id, m.seq FROM messages m JOIN sessions s ON s.id = m.session_id WHERE m.seq > s.last_seq`,
			func(r []any) { add("messages/%v/%v: last_seq を超えています", r[0], r[1]) }); err != nil {
			return err
		}

		jsonCols := []struct {
			query string
			name  func([]any) string
		}{
			{`SELECT id FROM sessions WHERE NOT json_valid(harness_sessions)`, func(r []any) string { return fmt.Sprintf("sessions/%v: harness_sessions", r[0]) }},
			{`SELECT session_id, seq, part_no FROM parts WHERE NOT json_valid(data)`, func(r []any) string { return fmt.Sprintf("parts/%v/%v/%v", r[0], r[1], r[2]) }},
			{`SELECT seq FROM journal WHERE NOT json_valid(data)`, func(r []any) string { return fmt.Sprintf("journal/%v", r[0]) }},
			{`SELECT name FROM config WHERE NOT json_valid(value)`, func(r []any) string { return fmt.Sprintf("config/%v", r[0]) }},
		}
		for _, c := range jsonCols {
			if err := each(c.query, func(r []any) { add("%s: JSON が不正です", c.name(r)) }); err != nil {
				return err
			}
		}

		return verifyChunks(ctx, tx, func(sid string, seq int64) { add("shell_chunks/%s/%d: 出力チャンクが不整合です", sid, seq) })
	})
	return problems, err
}

// verifyChunks はメッセージごとにチャンクの並びと output_bytes・output_truncated を突き合わせる。
func verifyChunks(ctx context.Context, tx *sql.Tx, bad func(sid string, seq int64)) error {
	rows, err := tx.QueryContext(ctx, `SELECT m.session_id, m.seq, m.output_bytes, m.output_truncated, c.chunk_no, length(c.data)
		FROM messages m LEFT JOIN shell_chunks c ON c.session_id = m.session_id AND c.seq = m.seq
		WHERE m.output_bytes IS NOT NULL OR m.output_truncated = 1 OR c.chunk_no IS NOT NULL
		ORDER BY m.session_id, m.seq, c.chunk_no`)
	if err != nil {
		return err
	}
	defer rows.Close()
	type chunk struct{ no, size int64 }
	var (
		cur struct {
			sid string
			seq int64
		}
		have      bool
		total     sql.NullInt64
		truncated bool
		chunks    []chunk
	)
	check := func() {
		if !have {
			return
		}
		var sum int64
		ok := !(!total.Valid && len(chunks) > 0) && len(chunks) <= ShellMaxChunks
		for i, c := range chunks {
			sum += c.size
			last := i == len(chunks)-1
			if c.size == 0 || c.size > ShellChunkSize || (!last && c.size != ShellChunkSize) ||
				(i > 0 && c.no != chunks[i-1].no+1) {
				ok = false
			}
		}
		if ok && !truncated && (sum != total.Int64 || (len(chunks) > 0 && chunks[0].no != 0)) {
			ok = false
		}
		// 古いチャンクを消したなら 160 個が残り、消した分（すべて 64KB）と残りの合計が累計に合う
		if ok && truncated && (len(chunks) != ShellMaxChunks || chunks[0].no == 0 || chunks[0].no*ShellChunkSize+sum != total.Int64) {
			ok = false
		}
		if !ok {
			bad(cur.sid, cur.seq)
		}
	}
	for rows.Next() {
		var sid string
		var seq int64
		var outBytes, no, size sql.NullInt64
		var trunc sql.NullBool
		if err := rows.Scan(&sid, &seq, &outBytes, &trunc, &no, &size); err != nil {
			return err
		}
		if !have || sid != cur.sid || seq != cur.seq {
			check()
			cur.sid, cur.seq, have = sid, seq, true
			total, truncated, chunks = outBytes, trunc.Valid && trunc.Bool, chunks[:0]
		}
		if no.Valid {
			chunks = append(chunks, chunk{no.Int64, size.Int64})
		}
	}
	if err := rows.Err(); err != nil {
		return err
	}
	check()
	return nil
}

// ExportFile は export が書く 1 ファイル。Commit で出力先に現れ、Abort で跡を残さず消える。
type ExportFile interface {
	io.Writer
	Commit() error
	Abort()
}

const (
	// exportStemMax はファイル名（拡張子 `.md` と衝突回避の `-数字` を足す前）の最大バイト数。
	exportStemMax = 255 - len(".md") - 12
	// exportDirMax はディレクトリ名の最大バイト数。
	exportDirMax = 255
)

// shortenName は max バイトを超える名前を UTF-8 の境界で切り詰め、元の名前の 8 桁のハッシュを付ける。
func shortenName(name, original string, max int) string {
	if len(name) <= max {
		return name
	}
	sum := sha256.Sum256([]byte(original))
	hash := hex.EncodeToString(sum[:4])
	cut := max - len(hash) - 1
	for cut > 0 && !utf8.RuneStart(name[cut]) {
		cut--
	}
	return name[:cut] + "-" + hash
}

// safeSegment はパスの 1 段に使えない文字を `_` にする。空・`.`・`..` は `_`。
func safeSegment(s string, max int) string {
	x := strings.Map(func(r rune) rune {
		if unicode.IsControl(r) || strings.ContainsRune(`<>:"/\|?*`, r) {
			return '_'
		}
		return r
	}, strings.ToValidUTF8(s, "_"))
	if x == "" || x == "." || x == ".." {
		return "_"
	}
	return shortenName(x, s, max)
}

func formatTime(ms int64) string {
	return time.UnixMilli(ms).UTC().Format("2006-01-02 15:04:05 UTC")
}

type exportThread struct {
	sessionID, repoName, branch string
	createdAt                   int64
}

// Export はスレッドごとに `<リポジトリ名>/<ブランチ>.md` を create で開いて Markdown を書き、
// 書いたファイルの数を返す。名前が重なれば `-1`・`-2`… を付ける。シェル出力はチャンクごとに流し、
// 割れた UTF-8 の持ち越しはメッセージごとに閉じる。
func (s *Store) Export(ctx context.Context, create func(rel string) (ExportFile, error)) (int, error) {
	n := 0
	err := s.readTx(ctx, func(tx *sql.Tx) error {
		var threads []exportThread
		rows, err := tx.QueryContext(ctx, `SELECT s.id, coalesce(r.name, ''), s.branch, s.created_at
			FROM sessions s LEFT JOIN repos r ON r.id = s.repo_id ORDER BY r.name, s.branch, s.id`)
		if err != nil {
			return err
		}
		for rows.Next() {
			var t exportThread
			if err := rows.Scan(&t.sessionID, &t.repoName, &t.branch, &t.createdAt); err != nil {
				rows.Close()
				return err
			}
			threads = append(threads, t)
		}
		if err := errors.Join(rows.Err(), rows.Close()); err != nil {
			return err
		}
		used := map[string]bool{}
		for _, t := range threads {
			base := safeSegment(t.repoName, exportDirMax) + "/" + safeSegment(t.branch, exportStemMax)
			rel := base + ".md"
			for i := 1; used[rel]; i++ {
				rel = fmt.Sprintf("%s-%d.md", base, i)
			}
			used[rel] = true
			f, err := create(rel)
			if err != nil {
				return fmt.Errorf("%s: %w", rel, err)
			}
			if err := exportThreadTo(ctx, tx, t, f); err != nil {
				f.Abort()
				return fmt.Errorf("%s: %w", rel, err)
			}
			if err := f.Commit(); err != nil {
				return fmt.Errorf("%s: %w", rel, err)
			}
			n++
		}
		return nil
	})
	return n, err
}

func exportThreadTo(ctx context.Context, tx *sql.Tx, t exportThread, f io.Writer) error {
	w := bufio.NewWriterSize(f, 64*1024)
	fmt.Fprintf(w, "# %s / %s\n\n作成日時: %s\n", t.repoName, t.branch, formatTime(t.createdAt))

	rows, err := tx.QueryContext(ctx, `SELECT `+messageCols+` FROM messages WHERE session_id = ? ORDER BY seq`, t.sessionID)
	if err != nil {
		return err
	}
	var msgs []Message
	for rows.Next() {
		m, err := scanMessage(rows)
		if err != nil {
			rows.Close()
			return err
		}
		msgs = append(msgs, m)
	}
	if err := errors.Join(rows.Err(), rows.Close()); err != nil {
		return err
	}

	for _, m := range msgs {
		head := []string{fmt.Sprint(m.Seq), string(m.Role), string(m.Kind)}
		if m.Harness != nil {
			ai := string(*m.Harness)
			for _, p := range []*string{m.Model, m.Effort} {
				if p != nil && *p != "" {
					ai += " / " + *p
				}
			}
			head = append(head, ai)
		}
		head = append(head, string(m.Status))
		if m.ExitCode != nil {
			head = append(head, fmt.Sprintf("exit %d", *m.ExitCode))
		}
		head = append(head, formatTime(m.CreatedAt))
		fmt.Fprintf(w, "\n## %s\n", strings.Join(head, " · "))

		if m.Kind == protocol.HistKindShell {
			if err := exportShell(ctx, tx, m, w); err != nil {
				return err
			}
			continue
		}
		if m.Content != "" {
			fmt.Fprintf(w, "\n%s\n", m.Content)
		}
		if err := exportParts(ctx, tx, m, w); err != nil {
			return err
		}
	}
	return w.Flush()
}

func exportParts(ctx context.Context, tx *sql.Tx, m Message, w *bufio.Writer) error {
	rows, err := tx.QueryContext(ctx, `SELECT kind, data FROM parts WHERE session_id = ? AND seq = ? ORDER BY part_no`, m.SessionID, m.Seq)
	if err != nil {
		return err
	}
	defer rows.Close()
	for rows.Next() {
		var kind, data string
		if err := rows.Scan(&kind, &data); err != nil {
			return err
		}
		p, err := decodePart(protocol.PartKind(kind), data)
		if err != nil {
			fmt.Fprintf(w, "\n（読めないパート: %s）\n", kind)
			continue
		}
		switch p.Kind {
		case protocol.PartKindText:
			fmt.Fprintf(w, "\n%s\n", p.Text)
		case protocol.PartKindTool:
			fmt.Fprintf(w, "\n- %s: %s（%s）\n", p.Name, p.Summary, p.State)
		case protocol.PartKindFileEdit:
			fmt.Fprintf(w, "\n- %s +%d -%d\n", p.Path, p.Added, p.Removed)
		case protocol.PartKindCompaction:
			fmt.Fprintf(w, "\n（会話を要約しました: %s）\n\n%s\n", p.Reason, p.Summary)
		}
	}
	return rows.Err()
}

// exportShell はコマンドと出力を、4 文字下げのコードブロックで書く（出力に ``` があっても崩れない）。
func exportShell(ctx context.Context, tx *sql.Tx, m Message, w *bufio.Writer) error {
	indent := func(s string) string { return strings.ReplaceAll(s, "\n", "\n    ") }
	fmt.Fprintf(w, "\n    $ %s\n", indent(m.Content))
	if m.OutputTruncated != nil && *m.OutputTruncated {
		w.WriteString("\n（古い出力は消えています）\n")
	}
	rows, err := tx.QueryContext(ctx, `SELECT data FROM shell_chunks WHERE session_id = ? AND seq = ? ORDER BY chunk_no`, m.SessionID, m.Seq)
	if err != nil {
		return err
	}
	defer rows.Close()
	var dec utf8stream.Decoder
	started := false
	write := func(s string) {
		if s == "" {
			return
		}
		if !started {
			w.WriteString("\n    ")
			started = true
		}
		w.WriteString(indent(s))
	}
	for rows.Next() {
		var data []byte
		if err := rows.Scan(&data); err != nil {
			return err
		}
		write(dec.Push(data))
	}
	if err := rows.Err(); err != nil {
		return err
	}
	// 持ち越しはこのメッセージの中だけ。次のメッセージのバイトとはつなげない
	write(dec.Finish())
	if started {
		w.WriteString("\n")
	}
	return nil
}
