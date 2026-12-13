package protocol

// 05「AI・チャット・シェル」のメッセージの data。

// AiModels は `ai.models` の data。
type AiModels struct {
	Harness HarnessKind `json:"harness"`
}

// AiModel は `ai.models` の応答に入るモデル1件。
type AiModel struct {
	ID string `json:"id"`
	// ハーネスの段階名そのまま。対応しなければ空
	Efforts       []string `json:"efforts"`
	DefaultEffort *string  `json:"defaultEffort" tstype:"string | null,required"`
}

// AiModelsResponse は `ai.models` の応答の data。
type AiModelsResponse struct {
	Models []AiModel `json:"models"`
}

// AiCommands は `ai.commands` の data。
type AiCommands struct {
	SessionID string `json:"sessionId"`
}

// AiCommand は `ai.commands` の応答に入るハーネス側のコマンド1件。
// Name は `/` を付けない名前（スキルは `skill:` 付き）。
type AiCommand struct {
	Name        string `json:"name"`
	Description string `json:"description"`
	// extension / prompt / skill など、ハーネス側の出どころ
	Source string `json:"source"`
}

// AiCommandsResponse は `ai.commands` の応答の data。
type AiCommandsResponse struct {
	Commands []AiCommand `json:"commands"`
}

// ChatSend は `chat.send` の data。
type ChatSend struct {
	SessionID string      `json:"sessionId"`
	Harness   HarnessKind `json:"harness"`
	Model     string      `json:"model"`
	// ハーネスが対応しなければ null
	Effort *string `json:"effort" tstype:"string | null,required"`
	Text   string  `json:"text"`
	// 指定するとその `seq` 以降の履歴を消してハーネス会話を初期化してから送り直す
	RewindFromSeq *uint64 `json:"rewindFromSeq,omitzero" tstype:"number | null"`
}

// ChatSendResponse は `chat.send` の応答の data。
type ChatSendResponse struct {
	RunID string `json:"runId"`
	// このハーネスがこのスレッドで初めて使われ、それまでの会話を知らないとき true
	HarnessContextFresh bool `json:"harnessContextFresh"`
}

// ChatChunk は `chat.chunk` の data。`part` は 04 のパートと同じ形。
type ChatChunk struct {
	SessionID string `json:"sessionId"`
	RunID     string `json:"runId"`
	Part      Part   `json:"part"`
}

// ChatStatus は `chat.done` の `status`。
type ChatStatus string

const (
	ChatStatusCompleted ChatStatus = "completed"
	ChatStatusAborted   ChatStatus = "aborted"
	ChatStatusFailed    ChatStatus = "failed"
)

// Usage は `chat.done` の `usage`。トークン数。
type Usage struct {
	Input  uint64 `json:"input"`
	Output uint64 `json:"output"`
}

// ChatDone は `chat.done` の data。
type ChatDone struct {
	SessionID string     `json:"sessionId"`
	RunID     string     `json:"runId"`
	Status    ChatStatus `json:"status"`
	Error     *ErrorBody `json:"error" tstype:"ErrorBody | null,required"`
	// 取れなければ null
	Usage *Usage `json:"usage" tstype:"Usage | null,required"`
	// 再同期のために貯めた `chat.chunk` を上限で省いたとき true
	Truncated bool `json:"truncated"`
}

// ChatAbort は `chat.abort` の data。
type ChatAbort struct {
	RunID string `json:"runId"`
}

// ShellExec は `shell.exec` の data。
type ShellExec struct {
	SessionID string `json:"sessionId"`
	Command   string `json:"command"`
}

// ShellExecResponse は `shell.exec` の応答の data。
type ShellExecResponse struct {
	RunID string `json:"runId"`
}

// ShellChunk は `shell.chunk` の data。
type ShellChunk struct {
	SessionID string `json:"sessionId"`
	RunID     string `json:"runId"`
	Data      string `json:"data"`
}

// ShellExitStatus は `shell.exit` の `status`。
type ShellExitStatus string

const (
	ShellExitStatusExited  ShellExitStatus = "exited"
	ShellExitStatusAborted ShellExitStatus = "aborted"
)

// ShellExit は `shell.exit` の data。
type ShellExit struct {
	SessionID string          `json:"sessionId"`
	RunID     string          `json:"runId"`
	Status    ShellExitStatus `json:"status"`
	// aborted のときは null
	ExitCode  *int64 `json:"exitCode" tstype:"number | null,required"`
	Truncated bool   `json:"truncated"`
}

// ShellOutput は `shell.output`：完了済みシェルの保存出力をバイト offset から読む。
// 最初は 0、以降は応答の nextOffset を使う。
type ShellOutput struct {
	SessionID string `json:"sessionId"`
	Seq       uint64 `json:"seq"`
	Offset    uint64 `json:"offset"`
}

// ShellOutputResponse の出力は不正な UTF-8 を置換文字で表示する。nextOffset は元のバイト単位。
type ShellOutputResponse struct {
	Data       string  `json:"data"`
	NextOffset *uint64 `json:"nextOffset" tstype:"number | null,required"`
}

// ShellAbort は `shell.abort` の data。
type ShellAbort struct {
	RunID string `json:"runId"`
}
