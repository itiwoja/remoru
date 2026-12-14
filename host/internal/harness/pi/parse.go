package pi

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"math"
	"slices"
	"strings"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

// Pi の thinking level の並び（`--thinking`）。
var thinkingLevels = []string{"off", "minimal", "low", "medium", "high", "xhigh", "max"}

// Pi 本体の既定の thinking level。
const defaultThinkingLevel = "medium"

const (
	rpcIDModels   = "remoru-models"
	rpcIDCommands = "remoru-commands"
	rpcIDState    = "remoru-state"
	rpcIDPrompt   = "remoru-prompt"
	rpcIDCompact  = "remoru-compact"
	// 作業の行の summary の上限文字数
	maxToolSummaryChars = 120
)

// obj は RPC の 1 行の JSON。型が合わない値は無いものとして扱う（Pi の版の違いで止まらないように）。
type obj map[string]any

func decodeObj(line string) (obj, error) {
	var v any
	if err := json.Unmarshal([]byte(line), &v, jsontext.AllowDuplicateNames(true)); err != nil {
		return nil, harness.Errorf(harness.KindProtocol, "RPC の JSON 解析に失敗しました: %v", err)
	}
	m, ok := v.(map[string]any)
	if !ok {
		return nil, harness.Errorf(harness.KindProtocol, "RPC の行が JSON オブジェクトではありません")
	}
	return obj(m), nil
}

func (o obj) str(k string) (string, bool) {
	s, ok := o[k].(string)
	return s, ok
}

func (o obj) s(k string) string { s, _ := o.str(k); return s }

func (o obj) boolean(k string) (bool, bool) {
	b, ok := o[k].(bool)
	return b, ok
}

func (o obj) sub(k string) obj {
	m, _ := o[k].(map[string]any)
	return obj(m)
}

func (o obj) u64(k string) (uint64, bool) {
	f, ok := o[k].(float64)
	if !ok || f < 0 || f != math.Trunc(f) || f > math.MaxUint64 {
		return 0, false
	}
	return uint64(f), true
}

// buildRunArgs は `pi --mode rpc` の引数を組み立てる。
// ツールと MCP は Pi の設定に任せ、remoru からは変えない（remoru は Pi のラッパー）。
func buildRunArgs(req harness.RunRequest) []string {
	args := []string{"--mode", "rpc"}
	if req.Model != "" {
		args = append(args, "--model", req.Model)
	}
	if req.Effort != "" {
		args = append(args, "--thinking", req.Effort)
	}
	if req.SessionID != "" {
		args = append(args, "--session-id", req.SessionID)
	}
	return args
}

// rawModels は get_available_models の応答から data.models を取り出す。
func rawModels(line string) ([]obj, error) {
	o, err := decodeObj(line)
	if err != nil {
		return nil, err
	}
	if o.s("type") != "response" {
		return nil, harness.Errorf(harness.KindProtocol, "get_available_models の応答ではありません")
	}
	if ok, _ := o.boolean("success"); !ok {
		msg, has := o.str("error")
		if !has {
			msg = "モデル一覧の取得に失敗しました"
		}
		return nil, &harness.Error{Kind: harness.KindCommandFailed, Msg: msg}
	}
	if o.s("command") != "get_available_models" {
		return nil, harness.Errorf(harness.KindProtocol, "get_available_models 以外の応答を受け取りました")
	}
	list, ok := o.sub("data")["models"].([]any)
	if !ok {
		return nil, harness.Errorf(harness.KindProtocol, "get_available_models の data.models が配列ではありません")
	}
	out := make([]obj, 0, len(list))
	for _, v := range list {
		if m, ok := v.(map[string]any); ok {
			out = append(out, obj(m))
		} else {
			out = append(out, obj{})
		}
	}
	return out, nil
}

// parseModels は get_available_models の応答をモデルの一覧にする。
func parseModels(line string) ([]protocol.AiModel, error) {
	models, err := rawModels(line)
	if err != nil {
		return nil, err
	}
	result := make([]protocol.AiModel, 0, len(models))
	providers := make([]string, 0, len(models))
	for _, m := range models {
		// type が chat 以外（classifier・image など）はチャットに使わない
		if t, ok := m.str("type"); ok && t != "chat" {
			continue
		}
		id, ok := m.str("id")
		if !ok {
			continue
		}
		if p := m.s("provider"); p != "" {
			id = p + "/" + id
		}
		reasoning, _ := m.boolean("reasoning")
		levelMap, _ := m["thinkingLevelMap"].(map[string]any)
		efforts, def := thinkingEfforts(reasoning, levelMap)
		name := strings.TrimSpace(m.s("name"))
		if name == "" {
			name = m.s("id")
		}
		result = append(result, protocol.AiModel{ID: id, Name: name, Efforts: efforts, DefaultEffort: def})
		providers = append(providers, m.s("provider"))
	}
	// 同じ名前のモデルが複数のプロバイダーにあれば、名前の後ろにプロバイダーを付けて見分ける
	count := map[string]int{}
	for _, r := range result {
		count[r.Name]++
	}
	for i := range result {
		if count[result[i].Name] > 1 && providers[i] != "" {
			result[i].Name += " (" + providers[i] + ")"
		}
	}
	return result, nil
}

// parseCommands は get_commands の応答をコマンドの一覧にする。
func parseCommands(line string) ([]protocol.AiCommand, error) {
	o, err := decodeObj(line)
	if err != nil {
		return nil, err
	}
	if o.s("type") != "response" {
		return nil, harness.Errorf(harness.KindProtocol, "get_commands の応答ではありません")
	}
	if ok, _ := o.boolean("success"); !ok {
		msg, has := o.str("error")
		if !has {
			msg = "コマンド一覧の取得に失敗しました"
		}
		return nil, &harness.Error{Kind: harness.KindCommandFailed, Msg: msg}
	}
	if o.s("command") != "get_commands" {
		return nil, harness.Errorf(harness.KindProtocol, "get_commands 以外の応答を受け取りました")
	}
	list, ok := o.sub("data")["commands"].([]any)
	if !ok {
		return nil, harness.Errorf(harness.KindProtocol, "get_commands の data.commands が配列ではありません")
	}
	result := make([]protocol.AiCommand, 0, len(list))
	for _, v := range list {
		m, ok := v.(map[string]any)
		if !ok {
			continue
		}
		c := obj(m)
		name, ok := c.str("name")
		if !ok || strings.TrimSpace(name) == "" {
			continue
		}
		result = append(result, protocol.AiCommand{
			Name:        name,
			Description: c.s("description"),
			Source:      c.s("source"),
		})
	}
	return result, nil
}

// thinkingEfforts は Pi の getSupportedThinkingLevels・clampThinkingLevel と同じ規則で、effort の一覧と既定を決める。
func thinkingEfforts(reasoning bool, levelMap map[string]any) ([]string, *string) {
	efforts := []string{}
	if !reasoning {
		// 05：effort に対応しないモデルは空
		return efforts, nil
	}
	for _, level := range thinkingLevels {
		v, present := levelMap[level]
		if present && v == nil {
			continue
		}
		if (level == "xhigh" || level == "max") && !present {
			continue
		}
		efforts = append(efforts, level)
	}
	return efforts, clampDefault(efforts)
}

func clampDefault(efforts []string) *string {
	if len(efforts) == 0 {
		return nil
	}
	target := slices.Index(thinkingLevels, defaultThinkingLevel)
	for _, c := range thinkingLevels[target:] {
		if slices.Contains(efforts, c) {
			return &c
		}
	}
	for i := target - 1; i >= 0; i-- {
		if c := thinkingLevels[i]; slices.Contains(efforts, c) {
			return &c
		}
	}
	return &efforts[0]
}

// parsed は 1 行を読んだ結果。
type parsed struct {
	events []harness.Event
	done   *harness.Done
}

type toolMeta struct {
	summary  string
	filePath string
}

// parser は Pi の RPC の出力行を実行のイベントに変える。子プロセスなしでテストできる。
type parser struct {
	pending        map[string]string
	sessionEmitted bool
	tools          map[string]toolMeta
	in, out        uint64
	hasUsage       bool
	lastErr        *string
	lastAborted    bool
	// 要約だけの実行（compact の応答で終わる）
	compact bool
	// compact の実行で compaction パートを送った
	compactionSent bool
	// 本文のブロックの境目に空行を入れる（応答ごと・contentIndex ごと）
	msgNo uint64
	text  harness.TextJoiner
}

func newParser() *parser {
	return newParserWith(map[string]string{rpcIDState: "get_state", rpcIDPrompt: "prompt"})
}

// newCompactParser は要約だけの実行（get_state と compact）の parser。
func newCompactParser() *parser {
	p := newParserWith(map[string]string{rpcIDState: "get_state", rpcIDCompact: "compact"})
	p.compact = true
	return p
}

func newParserWith(reqs map[string]string) *parser {
	return &parser{pending: reqs, tools: map[string]toolMeta{}}
}

func (p *parser) usage() *protocol.Usage {
	if !p.hasUsage {
		return nil
	}
	return &protocol.Usage{Input: p.in, Output: p.out}
}

func (p *parser) failed(msg string) *harness.Done {
	d := harness.Failed(protocol.ErrorCodeHarnessUnavailable, msg, p.usage())
	return &d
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
	typ, ok := o.str("type")
	if !ok {
		return parsed{}, harness.Errorf(harness.KindProtocol, "RPC レコードに type がありません")
	}
	switch typ {
	case "response":
		return p.response(o), nil
	case "message_update":
		return p.messageUpdate(o), nil
	case "tool_execution_start":
		return p.toolStart(o), nil
	case "tool_execution_end":
		return p.toolEnd(o), nil
	case "message_end":
		p.messageEnd(o)
	case "compaction_end":
		return p.compactionEnd(o), nil
	case "auto_retry_end":
		if ok, has := o.boolean("success"); has && !ok {
			if e, has := o.str("finalError"); has {
				p.lastErr = &e
			}
		}
	case "agent_settled":
		aborted, _ := o.boolean("aborted")
		var d harness.Done
		switch {
		case aborted || p.lastAborted:
			d = harness.Aborted(p.usage())
		case p.lastErr != nil:
			d = harness.Failed(protocol.ErrorCodeHarnessUnavailable, *p.lastErr, p.usage())
			p.lastErr = nil
		default:
			d = harness.Completed(p.usage())
		}
		return parsed{done: &d}, nil
	}
	return parsed{}, nil
}

// finishOnEOF は agent_settled の前に stdout が閉じたときの結果。
func (p *parser) finishOnEOF(status, stderrTail string) harness.Done {
	msg := "Pi プロセスが応答完了前に終了しました"
	if status != "" {
		msg += "（" + status + "）"
	}
	if stderrTail != "" {
		msg += ": " + stderrTail
	}
	return harness.Failed(protocol.ErrorCodeHarnessUnavailable, msg, p.usage())
}

func (p *parser) response(o obj) parsed {
	command := o.s("command")
	success, _ := o.boolean("success")
	id, hasID := o.str("id")
	// parse のエラーはコマンドを解釈できていないので id が付かないことがある
	if command == "parse" && !success {
		if hasID {
			if _, ok := p.pending[id]; !ok {
				return parsed{}
			}
			delete(p.pending, id)
		}
		msg, ok := o.str("error")
		if !ok {
			msg = "Pi がコマンドを解釈できませんでした"
		}
		return parsed{done: p.failed(msg)}
	}
	if !hasID || p.pending[id] != command || command == "" {
		return parsed{}
	}
	delete(p.pending, id)
	switch command {
	case "get_state":
		if !success || p.sessionEmitted {
			return parsed{}
		}
		if sid := o.sub("data").s("sessionId"); sid != "" {
			p.sessionEmitted = true
			return parsed{events: []harness.Event{{SessionID: sid}}}
		}
	case "compact":
		if !success {
			msg, ok := o.str("error")
			if !ok {
				msg = "会話を要約できませんでした"
			}
			if aborted, _ := o.boolean("aborted"); aborted {
				d := harness.Aborted(p.usage())
				return parsed{done: &d}
			}
			return parsed{done: p.failed(msg)}
		}
		data := o.sub("data")
		var events []harness.Event
		// compaction_end で受け取っていれば、パートも使った分もそちらで数え済み
		if !p.compactionSent {
			p.compactionSent = true
			p.addUsage(data.sub("usage"))
			events = append(events, part(compactionPart(protocol.CompactionManual, data)))
		}
		d := harness.Completed(p.usage())
		return parsed{events: events, done: &d}
	case "prompt":
		if !success {
			msg, ok := o.str("error")
			if !ok {
				msg = "プロンプトの受付に失敗しました"
			}
			return parsed{done: p.failed(msg)}
		}
		// disposition が handled なら agent_settled は来ない
		if o.sub("data").s("disposition") == "handled" {
			d := harness.Completed(p.usage())
			return parsed{done: &d}
		}
	}
	return parsed{}
}

func (p *parser) messageUpdate(o obj) parsed {
	ame := o.sub("assistantMessageEvent")
	switch ame.s("type") {
	case "text_delta":
		if d := ame.s("delta"); d != "" {
			idx, _ := ame.u64("contentIndex")
			d = p.text.Text(fmt.Sprintf("%d:%d", p.msgNo, idx), d)
			return parsed{events: []harness.Event{part(protocol.Part{Kind: protocol.PartKindText, Text: d})}}
		}
	case "error":
		if msg, ok := ame.sub("error").str("errorMessage"); ok {
			p.lastErr = &msg
		}
	}
	return parsed{}
}

func (p *parser) toolStart(o obj) parsed {
	id, name := o.s("toolCallId"), o.s("toolName")
	args := o.sub("args")
	summary := summarizeArgs(args)
	if id != "" {
		p.tools[id] = toolMeta{summary: summary, filePath: args.s("path")}
	}
	return parsed{events: []harness.Event{part(protocol.Part{
		Kind: protocol.PartKindTool, ToolID: id, Name: name, Summary: summary, State: protocol.ToolStateRunning,
	})}}
}

func (p *parser) toolEnd(o obj) parsed {
	id, name := o.s("toolCallId"), o.s("toolName")
	isErr, _ := o.boolean("isError")
	meta := p.tools[id]
	delete(p.tools, id)
	state := protocol.ToolStateDone
	if isErr {
		state = protocol.ToolStateFailed
	}
	events := []harness.Event{part(protocol.Part{
		Kind: protocol.PartKindTool, ToolID: id, Name: name, Summary: meta.summary, State: state,
	})}
	// edit などは成功すると result.details.patch（unified diff）を返す。
	// write は details を返さず消えた行数が分からないので、作業の行だけにする。
	if patch, ok := o.sub("result").sub("details").str("patch"); ok && !isErr {
		path := meta.filePath
		if path == "" {
			path = pathFromPatch(patch)
		}
		if path != "" {
			added, removed := harness.CountUnifiedDiffLines(patch)
			events = append(events, part(protocol.Part{Kind: protocol.PartKindFileEdit, Path: path, Added: added, Removed: removed}))
		}
	}
	return parsed{events: events}
}

func (p *parser) messageEnd(o obj) {
	p.msgNo++
	m := o.sub("message")
	if m.s("role") != "assistant" {
		return
	}
	p.addUsage(m.sub("usage"))
	reason, ok := m.str("stopReason")
	if !ok {
		return
	}
	switch reason {
	case "error":
		msg, ok := m.str("errorMessage")
		if !ok {
			msg = "モデルの応答でエラーが発生しました"
		}
		p.lastErr = &msg
		p.lastAborted = false
	case "aborted":
		p.lastAborted = true
	default:
		p.lastErr = nil
		p.lastAborted = false
	}
}

// addUsage は usage（input・output）を足す。無ければ何もしない。
func (p *parser) addUsage(u obj) {
	if u == nil {
		return
	}
	in, ok1 := u.u64("input")
	out, ok2 := u.u64("output")
	if ok1 && ok2 {
		p.in += in
		p.out += out
		p.hasUsage = true
	}
}

// compactionEnd は要約の終わり。結果があれば compaction パートにする。
// 要約だけの実行では、失敗・中断は compact の応答で決める。
func (p *parser) compactionEnd(o obj) parsed {
	result := o.sub("result")
	if result == nil {
		return parsed{}
	}
	p.addUsage(result.sub("usage"))
	reason := protocol.CompactionReason(o.s("reason"))
	switch reason {
	case protocol.CompactionManual, protocol.CompactionThreshold, protocol.CompactionOverflow:
	default:
		reason = protocol.CompactionThreshold
	}
	if p.compact {
		if p.compactionSent {
			return parsed{}
		}
		p.compactionSent = true
		reason = protocol.CompactionManual
	}
	return parsed{events: []harness.Event{part(compactionPart(reason, result))}}
}

// compactionPart は要約の結果（summary・tokensBefore・estimatedTokensAfter）からパートを作る。
func compactionPart(reason protocol.CompactionReason, result obj) protocol.Part {
	pt := protocol.Part{Kind: protocol.PartKindCompaction, Reason: reason, Summary: result.s("summary")}
	if v, ok := result.u64("tokensBefore"); ok {
		pt.TokensBefore = &v
	}
	// 見積もりなので小数のこともある
	if f, ok := result["estimatedTokensAfter"].(float64); ok && f >= 0 && f < math.MaxUint64 {
		v := uint64(math.Round(f))
		pt.TokensAfter = &v
	}
	return pt
}

func pathFromPatch(patch string) string {
	for line := range strings.Lines(patch) {
		rest, ok := strings.CutPrefix(strings.TrimRight(line, "\r\n"), "+++ ")
		if !ok {
			continue
		}
		rest = strings.TrimSpace(rest)
		rest = strings.TrimPrefix(rest, "b/")
		if rest != "" && rest != "/dev/null" {
			return rest
		}
	}
	return ""
}

func summarizeArgs(args obj) string {
	for _, k := range []string{"path", "command", "pattern", "query", "url"} {
		if v, ok := args.str(k); ok {
			return harness.TruncateChars(strings.TrimSpace(v), maxToolSummaryChars)
		}
	}
	return ""
}
