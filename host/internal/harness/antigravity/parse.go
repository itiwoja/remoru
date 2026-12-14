package antigravity

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"math"
	"path/filepath"
	"strconv"
	"strings"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

// 作業の行の summary の上限文字数
const maxToolSummaryChars = 120

// obj は stream-json の 1 行の JSON。型が合わない値は無いものとして扱う（agy の版の違いで止まらないように）。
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

func (o obj) s(k string) string { s, _ := o[k].(string); return s }

func (o obj) sub(k string) obj {
	m, _ := o[k].(map[string]any)
	return obj(m)
}

func (o obj) u64(k string) uint64 {
	f, ok := o[k].(float64)
	if !ok || f < 0 || f != math.Trunc(f) || f > math.MaxUint64 {
		return 0
	}
	return uint64(f)
}

// parsed は 1 行を読んだ結果。
type parsed struct {
	events []harness.Event
	done   *harness.Done
}

// parser は stream-json の行を実行のイベントに変える。子プロセスなしでテストできる。
type parser struct {
	cwd            string
	compact        bool
	sessionEmitted bool
	// 作業の行（step_index ごと）の最後に送った状態
	tools          map[string]protocol.ToolState
	checkpoints    map[string]bool
	compactionSent bool
	in, out        uint64
	hasUsage       bool
	// 本文の step の境目に空行を入れる
	text harness.TextJoiner
}

func newParser(cwd string, compact bool) *parser {
	return &parser{cwd: cwd, compact: compact, tools: map[string]protocol.ToolState{}, checkpoints: map[string]bool{}}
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
	ev := o.s("event")
	body := o.sub(ev)
	var res parsed
	sid := o.s("conversation_id")
	if sid == "" {
		sid = body.s("conversation_id")
	}
	if sid != "" && !p.sessionEmitted {
		p.sessionEmitted = true
		res.events = append(res.events, harness.Event{SessionID: sid})
	}
	var more parsed
	switch ev {
	case "step_update":
		more = p.step(body)
	case "result":
		more = p.result(body)
	}
	res.events = append(res.events, more.events...)
	res.done = more.done
	return res, nil
}

func (p *parser) step(st obj) parsed {
	state := strings.ToUpper(st.s("state"))
	id := "step-" + strconv.FormatUint(st.u64("step_index"), 10)
	switch st.s("step_type") {
	case "agent_response":
		if t := st.s("text_delta"); t != "" {
			t = p.text.Text(id, t)
			return parsed{events: []harness.Event{part(protocol.Part{Kind: protocol.PartKindText, Text: t})}}
		}
	case "tool":
		ts := toolState(state)
		if prev, seen := p.tools[id]; seen && prev == ts {
			return parsed{}
		}
		p.tools[id] = ts
		info := st.sub("tool_info")
		name := st.s("tool_name")
		if name == "" {
			name = info.s("name")
		}
		return parsed{events: []harness.Event{part(protocol.Part{
			Kind: protocol.PartKindTool, ToolID: id, Name: name, Summary: summarize(info.sub("parameters"), p.cwd), State: ts,
		})}}
	case "checkpoint":
		// 会話の要約（/compact か、文脈の上限の手前での自動の要約）。本文とトークン数は出ない
		if state != "DONE" || p.checkpoints[id] {
			return parsed{}
		}
		p.checkpoints[id] = true
		p.compactionSent = true
		reason := protocol.CompactionThreshold
		if p.compact {
			reason = protocol.CompactionManual
		}
		return parsed{events: []harness.Event{part(protocol.Part{Kind: protocol.PartKindCompaction, Reason: reason})}}
	}
	return parsed{}
}

// toolState は step の状態を作業の行の状態にする。
func toolState(state string) protocol.ToolState {
	switch state {
	case "DONE":
		return protocol.ToolStateDone
	case "ERROR", "ERRORED", "FAILED", "CANCELED", "CANCELLED":
		return protocol.ToolStateFailed
	}
	return protocol.ToolStateRunning
}

// result は実行の終わり。
func (p *parser) result(r obj) parsed {
	if u := r.sub("usage"); u != nil {
		p.in = u.u64("input_tokens") + u.u64("cache_read_tokens")
		p.out = u.u64("output_tokens")
		p.hasUsage = true
	}
	status := strings.ToUpper(r.s("status"))
	var d harness.Done
	switch {
	case status == "SUCCESS" && p.compact && !p.compactionSent:
		d = harness.Failed(protocol.ErrorCodeHarnessUnavailable, "会話を要約できませんでした", p.usage())
	case status == "SUCCESS":
		d = harness.Completed(p.usage())
	case status == "CANCELED" || status == "CANCELLED":
		d = harness.Aborted(p.usage())
	default:
		msg := strings.TrimSpace(r.s("error"))
		if msg == "" {
			msg = "Antigravity の実行が失敗しました（" + status + "）"
		}
		d = harness.Failed(protocol.ErrorCodeHarnessUnavailable, msg, p.usage())
	}
	return parsed{done: &d}
}

// finishOnEOF は result の前に stdout が閉じたときの結果。
func (p *parser) finishOnEOF(status, stderrTail string) harness.Done {
	msg := "Antigravity が応答完了前に終了しました"
	if status != "" {
		msg += "（" + status + "）"
	}
	if stderrTail != "" {
		msg += ": " + stderrTail
	}
	return harness.Failed(protocol.ErrorCodeHarnessUnavailable, msg, p.usage())
}

// summarize は作業の行に出す引数（パス・コマンドなど）。agy の引数名は大文字始まりなので、大小を問わずに探す。
func summarize(params obj, cwd string) string {
	lower := map[string]string{}
	for k, v := range params {
		if s, ok := v.(string); ok && strings.TrimSpace(s) != "" {
			lower[strings.ToLower(k)] = strings.TrimSpace(s)
		}
	}
	for _, k := range []string{"path", "absolutepath", "targetfile", "file_path", "directorypath", "searchpath", "commandline", "command", "query", "pattern", "url", "prompt"} {
		v, ok := lower[k]
		if !ok {
			continue
		}
		if strings.Contains(k, "path") || k == "targetfile" {
			v = relPath(v, cwd)
		}
		return harness.TruncateChars(v, maxToolSummaryChars)
	}
	return ""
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
