package protocol

// 05「AI・チャット・シェル」のメッセージの data。

// AiModels は `ai.models` の data。
type AiModels struct {
	Harness HarnessKind `json:"harness"`
}

// AiModel は `ai.models` の応答に入るモデル1件。
type AiModel struct {
	// 実行でハーネスに渡す値
	ID string `json:"id"`
	// 画面に出す正式なモデル名
	Name string `json:"name"`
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
	// コマンドを取るハーネス。省略ならリポジトリの既定のハーネス
	Harness *HarnessKind `json:"harness,omitzero" tstype:"HarnessKind | null"`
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

// AiProviders は `ai.providers` の data。
type AiProviders struct {
	Harness HarnessKind `json:"harness"`
}

// AiKeyStatus はプロバイダのクレデンシャルの状態。キーそのものはクライアントへ返さない。
type AiKeyStatus string

const (
	// API キーをハーネスの保存先に登録してある
	AiKeyStatusAPIKey AiKeyStatus = "api_key"
	// ハーネス自身のログイン（OAuth など）で登録してある
	AiKeyStatusOAuth AiKeyStatus = "oauth"
	// ホストの環境変数で渡されている
	AiKeyStatusEnv AiKeyStatus = "env"
	// 登録していない
	AiKeyStatusNone AiKeyStatus = "none"
)

// AiProvider は `ai.providers` の応答に入るプロバイダ1件。
type AiProvider struct {
	ID   string `json:"id"`
	Name string `json:"name"`
	// ユーザーが登録したプロバイダ（接続先とモデルを自分で決めたもの）なら true
	Custom    bool        `json:"custom"`
	KeyStatus AiKeyStatus `json:"keyStatus"`
	// 以下はカスタムのときだけ。組み込みは null と空
	BaseURL *string  `json:"baseUrl" tstype:"string | null,required"`
	API     *string  `json:"api" tstype:"string | null,required"`
	Models  []string `json:"models"`
	// 組み込みで API キーを登録できるなら true（カスタムは false）
	APIKey bool `json:"apiKey"`
	// アカウントでログインできるときのハーネスの表記。できなければ null
	LoginLabel *string `json:"loginLabel" tstype:"string | null,required"`
}

// AiProvidersResponse は `ai.providers` の応答の data（`ai.provider.save`・`ai.provider.delete` の応答も同じ形）。
type AiProvidersResponse struct {
	Providers []AiProvider `json:"providers"`
	// カスタムで選べる API の形式
	CustomAPIs []string `json:"customApis"`
}

// AiCustomProvider は `ai.provider.save` でカスタムを登録・変更するときの中身。
type AiCustomProvider struct {
	Name    string   `json:"name"`
	BaseURL string   `json:"baseUrl"`
	API     string   `json:"api"`
	Models  []string `json:"models"`
}

// AiProviderSave は `ai.provider.save` の data。
type AiProviderSave struct {
	Harness HarnessKind `json:"harness"`
	ID      string      `json:"id"`
	// 組み込みでは必須。カスタムで null なら登録済みのキーを残す
	APIKey *string `json:"apiKey" tstype:"string | null,required"`
	// カスタムのときだけ。null なら組み込みのキーの登録
	Custom *AiCustomProvider `json:"custom" tstype:"AiCustomProvider | null,required"`
}

// AiProviderDelete は `ai.provider.delete` の data。
type AiProviderDelete struct {
	Harness HarnessKind `json:"harness"`
	ID      string      `json:"id"`
}

// AiLoginStart は `ai.login.start` の data。
type AiLoginStart struct {
	Harness    HarnessKind `json:"harness"`
	ProviderID string      `json:"providerId"`
}

// AiLoginStartResponse は `ai.login.start` の応答の data。
type AiLoginStartResponse struct {
	LoginID string `json:"loginId"`
}

// AiLoginOption は入力の求め（select）の選択肢。
type AiLoginOption struct {
	ID          string `json:"id"`
	Label       string `json:"label"`
	Description string `json:"description"`
}

// AiLoginLink は案内に付くリンク。
type AiLoginLink struct {
	URL   string `json:"url"`
	Label string `json:"label"`
}

// AiLoginStepEvent は `ai.login.step` の data。
type AiLoginStepEvent struct {
	LoginID string      `json:"loginId"`
	Step    AiLoginStep `json:"step" tstype:"AiLoginStep"`
}

// AiLoginAnswer は `ai.login.answer` の data。
type AiLoginAnswer struct {
	LoginID  string `json:"loginId"`
	PromptID string `json:"promptId"`
	// select は選んだ id
	Value string `json:"value"`
}

// AiLoginCancel は `ai.login.cancel` の data。
type AiLoginCancel struct {
	LoginID string `json:"loginId"`
}

// ChatSend は `chat.send` の data。
type ChatSend struct {
	SessionID string      `json:"sessionId"`
	Harness   HarnessKind `json:"harness"`
	Model     string      `json:"model"`
	// ハーネスが対応しなければ null
	Effort *string `json:"effort" tstype:"string | null,required"`
	// images があれば空でよい
	Text string `json:"text"`
	// 添える画像。無ければ省略
	Images []ChatImage `json:"images,omitzero" tstype:"ChatImage[] | null"`
	// 指定するとその `seq` 以降の履歴を消してハーネス会話を初期化してから送り直す
	RewindFromSeq *uint64 `json:"rewindFromSeq,omitzero" tstype:"number | null"`
}

// ChatImage は `chat.send` に添える画像 1 枚。
type ChatImage struct {
	// image/png / image/jpeg / image/gif / image/webp
	MimeType string `json:"mimeType"`
	// 画像のバイト列の base64（標準の符号化、パディングあり）
	Data string `json:"data"`
}

// ChatNew は `chat.new` の data。
type ChatNew struct {
	SessionID string `json:"sessionId"`
}

// ChatResume は `chat.resume` の data。
type ChatResume struct {
	SessionID string      `json:"sessionId"`
	Harness   HarnessKind `json:"harness"`
}

// ChatCompact は `chat.compact` の data。
type ChatCompact struct {
	SessionID string      `json:"sessionId"`
	Harness   HarnessKind `json:"harness"`
	Model     string      `json:"model"`
	// ハーネスが対応しなければ null
	Effort *string `json:"effort" tstype:"string | null,required"`
	// 要約の方針の指示。無ければ null
	Instructions *string `json:"instructions" tstype:"string | null,required"`
}

// ChatCompactResponse は `chat.compact` の応答の data。
type ChatCompactResponse struct {
	RunID string `json:"runId"`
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
