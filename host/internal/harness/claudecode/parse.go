package claudecode

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"math"
	"path/filepath"
	"strings"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

// 作業の行の summary の上限文字数
const maxToolSummaryChars = 120

// 要約のあとに Claude Code が置く利用者の発言の書き出しと、要約の本文の見出し
const (
	compactSummaryLead = "This session is being continued from a previous conversation"
	compactSummaryHead = "Summary:\n"
)

// obj は stream-json の 1 行の JSON。型が合わない値は無いものとして扱う（Claude Code の版の違いで止まらないように）。
type obj map[string]any

func decodeObj(line string) (obj, error) {
	var v any
	if err := json.Unmarshal([]byte(line), &v, jsontext.AllowDuplicateNames(true)); err != nil {
		return nil, harness.Errorf(harness.KindProtocol, "stream-json の解析に失敗しました: %v", err)
	}
	m, ok := v.(map[string]any)
	if !ok {
		return nil, harness.Errorf(harness.KindProtocol, "stream-json の行が JSON オブジェクトではありません")
	}
	return obj(m), nil
}

func (o obj) str(k string) (string, bool) {
	s, ok := o[k].(string)
	return s, ok
}

func (o obj) s(k string) string { s, _ := o.str(k); return s }

func (o obj) boolean(k string) bool {
	b, _ := o[k].(bool)
	return b
}

func (o obj) sub(k string) obj {
	m, _ := o[k].(map[string]any)
	return obj(m)
}

func (o obj) list(k string) []obj {
	l, _ := o[k].([]any)
	out := make([]obj, 0, len(l))
	for _, v := range l {
		if m, ok := v.(map[string]any); ok {
			out = append(out, obj(m))
		}
	}
	return out
}

func (o obj) u64(k string) (uint64, bool) {
	f, ok := o[k].(float64)
	if !ok || f < 0 || f != math.Trunc(f) || f > math.MaxUint64 {
		return 0, false
	}
	return uint64(f), true
}

// parsed は 1 行を読んだ結果。
type parsed struct {
	events []harness.Event
	done   *harness.Done
}

type toolMeta struct {
	name    string
	summary string
}

// parser は stream-json の行を実行のイベントに変える。子プロセスなしでテストできる。
type parser struct {
	cwd            string
	compact        bool
	sessionEmitted bool
	tools          map[string]toolMeta
	in, out        uint64
	hasUsage       bool
	// 要約の区切りを見て、要約の本文を待っている
	pendingCompaction *protocol.Part
	compactionSent    bool
	// 本文のブロックの境目に空行を入れる（応答ごと・content block ごと）
	msgNo uint64
	text  harness.TextJoiner
}

func newParser(cwd string, compact bool) *parser {
	return &parser{cwd: cwd, compact: compact, tools: map[string]toolMeta{}}
}

func (p *parser) usage() *protocol.Usage {
	if !p.hasUsage {
		return nil
	}
	return &protocol.Usage{Input: p.in, Output: p.out}
}

func part(pt protocol.Part) harness.Event { return harness.Event{Part: &pt} }

// feed は stdout の 1 行（改行なし）を読む。
func (p *parser) feed(line string) (parsed, error) {
	if strings.TrimSpace(line) == "" {
		return parsed{}, nil
	}
	o, err := decodeObj(line)
	if err != nil {
		return parsed{}, err
	}
	var res parsed
	if sid := o.s("session_id"); sid != "" && !p.sessionEmitted {
		p.sessionEmitted = true
		res.events = append(res.events, harness.Event{SessionID: sid})
	}
	// サブエージェントの中の発言・作業は親の作業の行にまとめる（本文に混ぜない）
	if pid, ok := o.str("parent_tool_use_id"); ok && pid != "" {
		return res, nil
	}
	var more parsed
	switch o.s("type") {
	case "stream_event":
		more = p.streamEvent(o.sub("event"))
	case "assistant":
		more = p.assistant(o.sub("message"))
	case "user":
		more = p.user(o)
	case "system":
		more = p.system(o)
	case "result":
		more = p.result(o)
	}
	res.events = append(res.events, more.events...)
	res.done = more.done
	return res, nil
}

func (p *parser) streamEvent(ev obj) parsed {
	switch ev.s("type") {
	case "message_start":
		p.msgNo++
		return parsed{}
	case "content_block_delta":
	default:
		return parsed{}
	}
	d := ev.sub("delta")
	if d.s("type") != "text_delta" {
		return parsed{}
	}
	if t := d.s("text"); t != "" {
		idx, _ := ev.u64("index")
		t = p.text.Text(fmt.Sprintf("%d:%d", p.msgNo, idx), t)
		return parsed{events: []harness.Event{part(protocol.Part{Kind: protocol.PartKindText, Text: t})}}
	}
	return parsed{}
}

// assistant は 1 つの応答の全体。本文は stream_event で送り済みなので、作業の始まりだけを拾う。
func (p *parser) assistant(m obj) parsed {
	var events []harness.Event
	for _, b := range m.list("content") {
		if b.s("type") != "tool_use" {
			continue
		}
		id, name := b.s("id"), b.s("name")
		if id == "" {
			continue
		}
		if _, seen := p.tools[id]; seen {
			continue
		}
		meta := toolMeta{name: name, summary: summarizeInput(b.sub("input"), p.cwd)}
		p.tools[id] = meta
		events = append(events, part(protocol.Part{
			Kind: protocol.PartKindTool, ToolID: id, Name: name, Summary: meta.summary, State: protocol.ToolStateRunning,
		}))
	}
	return parsed{events: events}
}

// user はツールの結果と、要約のあとの本文。
func (p *parser) user(o obj) parsed {
	m := o.sub("message")
	// 要約の本文は文字列の発言で届く
	if text, ok := m["content"].(string); ok {
		if p.pendingCompaction != nil && strings.HasPrefix(text, compactSummaryLead) {
			pt := *p.pendingCompaction
			pt.Summary = compactSummary(text)
			p.pendingCompaction = nil
			p.compactionSent = true
			return parsed{events: []harness.Event{part(pt)}}
		}
		return parsed{}
	}
	result := o.sub("tool_use_result")
	var events []harness.Event
	for _, b := range m.list("content") {
		if b.s("type") != "tool_result" {
			continue
		}
		id := b.s("tool_use_id")
		meta, ok := p.tools[id]
		if !ok {
			continue
		}
		delete(p.tools, id)
		failed := b.boolean("is_error")
		state := protocol.ToolStateDone
		if failed {
			state = protocol.ToolStateFailed
		}
		events = append(events, part(protocol.Part{
			Kind: protocol.PartKindTool, ToolID: id, Name: meta.name, Summary: meta.summary, State: state,
		}))
		if !failed {
			if fe, ok := fileEdit(result, p.cwd); ok {
				events = append(events, part(fe))
			}
		}
	}
	return parsed{events: events}
}

// fileEdit は Edit・Write の結果（tool_use_result）を編集したファイルのカードにする。
func fileEdit(r obj, cwd string) (protocol.Part, bool) {
	path := r.s("filePath")
	if path == "" {
		return protocol.Part{}, false
	}
	var added, removed uint64
	_, hasPatch := r["structuredPatch"].([]any)
	switch {
	case r.s("type") == "create":
		// 新しく作ったファイルは中身の行数がそのまま増えた行
		content := r.s("content")
		added = uint64(strings.Count(content, "\n"))
		if content != "" && !strings.HasSuffix(content, "\n") {
			added++
		}
	case hasPatch:
		// Edit（type なし）と Write の上書き（type: update）は structuredPatch の行を数える
		for _, h := range r.list("structuredPatch") {
			lines, _ := h["lines"].([]any)
			for _, l := range lines {
				s, _ := l.(string)
				switch {
				case strings.HasPrefix(s, "+"):
					added++
				case strings.HasPrefix(s, "-"):
					removed++
				}
			}
		}
	default:
		// Read などファイルを変えないツール
		return protocol.Part{}, false
	}
	return protocol.Part{Kind: protocol.PartKindFileEdit, Path: relPath(path, cwd), Added: added, Removed: removed}, true
}

// system は要約の区切りを拾う。
func (p *parser) system(o obj) parsed {
	if o.s("subtype") != "compact_boundary" {
		return parsed{}
	}
	meta := o.sub("compact_metadata")
	reason := protocol.CompactionThreshold
	if p.compact || meta.s("trigger") == "manual" {
		reason = protocol.CompactionManual
	}
	pt := protocol.Part{Kind: protocol.PartKindCompaction, Reason: reason}
	if v, ok := meta.u64("pre_tokens"); ok {
		pt.TokensBefore = &v
	}
	if v, ok := meta.u64("post_tokens"); ok {
		pt.TokensAfter = &v
	}
	var res parsed
	// 前の区切りの本文が来なかったら、本文なしで送る
	if prev := p.flushCompaction(); prev != nil {
		res.events = append(res.events, *prev)
	}
	p.pendingCompaction = &pt
	return res
}

func (p *parser) flushCompaction() *harness.Event {
	if p.pendingCompaction == nil {
		return nil
	}
	ev := part(*p.pendingCompaction)
	p.pendingCompaction = nil
	p.compactionSent = true
	return &ev
}

// result は実行の終わり。
func (p *parser) result(o obj) parsed {
	u := o.sub("usage")
	if out, ok := u.u64("output_tokens"); ok {
		var in uint64
		for _, k := range []string{"input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"} {
			v, _ := u.u64(k)
			in += v
		}
		p.in, p.out, p.hasUsage = in, out, true
	}
	var res parsed
	if ev := p.flushCompaction(); ev != nil {
		res.events = append(res.events, *ev)
	}
	var d harness.Done
	switch {
	case o.boolean("is_error") || (o.s("subtype") != "" && o.s("subtype") != "success"):
		d = harness.Failed(protocol.ErrorCodeHarnessUnavailable, resultError(o), p.usage())
	case p.compact && !p.compactionSent:
		d = harness.Failed(protocol.ErrorCodeHarnessUnavailable, "会話を要約できませんでした", p.usage())
	default:
		d = harness.Completed(p.usage())
	}
	res.done = &d
	return res
}

func resultError(o obj) string {
	if s := strings.TrimSpace(o.s("result")); s != "" {
		return s
	}
	var msgs []string
	if l, ok := o["errors"].([]any); ok {
		for _, v := range l {
			if s, ok := v.(string); ok && s != "" {
				msgs = append(msgs, s)
			}
		}
	}
	if len(msgs) > 0 {
		return strings.Join(msgs, "\n")
	}
	if st := o.s("subtype"); st != "" && st != "success" {
		return "Claude Code の実行が失敗しました（" + st + "）"
	}
	return "Claude Code の実行が失敗しました"
}

// finishOnEOF は result の前に stdout が閉じたときの結果。
func (p *parser) finishOnEOF(status, stderrTail string) harness.Done {
	msg := "Claude Code が応答完了前に終了しました"
	if status != "" {
		msg += "（" + status + "）"
	}
	if stderrTail != "" {
		msg += ": " + stderrTail
	}
	return harness.Failed(protocol.ErrorCodeHarnessUnavailable, msg, p.usage())
}

func compactSummary(text string) string {
	if _, after, ok := strings.Cut(text, compactSummaryHead); ok {
		return strings.TrimSpace(after)
	}
	return strings.TrimSpace(text)
}

// relPath は cwd の中のパスを cwd からの相対にする。外なら絶対パスのまま。
func relPath(path, cwd string) string {
	if cwd == "" || !filepath.IsAbs(path) {
		return path
	}
	rel, err := filepath.Rel(cwd, path)
	if err != nil || rel == ".." || strings.HasPrefix(rel, "../") {
		return path
	}
	return rel
}

func summarizeInput(in obj, cwd string) string {
	for _, k := range []string{"file_path", "notebook_path", "path", "command", "pattern", "query", "url", "description", "prompt", "skill"} {
		if v, ok := in.str(k); ok && strings.TrimSpace(v) != "" {
			v = strings.TrimSpace(v)
			if k == "file_path" || k == "notebook_path" || k == "path" {
				v = relPath(v, cwd)
			}
			return harness.TruncateChars(v, maxToolSummaryChars)
		}
	}
	return ""
}
