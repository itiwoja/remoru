package protocol

// 05「ファイル・履歴」の履歴系メッセージの data。

// HistRole はメッセージの送り手。
type HistRole string

const (
	HistRoleUser      HistRole = "user"
	HistRoleAssistant HistRole = "assistant"
)

// HistKind はメッセージの種類。
type HistKind string

const (
	HistKindChat  HistKind = "chat"
	HistKindShell HistKind = "shell"
	// 会話の要約（role は assistant。user の発言を伴わない）
	HistKindCompact HistKind = "compact"
)

// HistStatus はメッセージの実行状態。
type HistStatus string

const (
	HistStatusRunning     HistStatus = "running"
	HistStatusComplete    HistStatus = "complete"
	HistStatusInterrupted HistStatus = "interrupted"
	HistStatusFailed      HistStatus = "failed"
)

// HistMessage は履歴のメッセージ1件。`parts` は assistant の chat だけ付き、それ以外は null。
// `createdAt` は ISO 8601 UTC の文字列。
type HistMessage struct {
	Seq             uint64       `json:"seq"`
	Role            HistRole     `json:"role"`
	Kind            HistKind     `json:"kind"`
	Content         string       `json:"content"`
	Harness         *HarnessKind `json:"harness" tstype:"HarnessKind | null,required"`
	Model           *string      `json:"model" tstype:"string | null,required"`
	Effort          *string      `json:"effort" tstype:"string | null,required"`
	Status          HistStatus   `json:"status"`
	ExitCode        *int64       `json:"exitCode" tstype:"number | null,required"`
	OutputBytes     *uint64      `json:"outputBytes" tstype:"number | null,required"`
	OutputTruncated *bool        `json:"outputTruncated" tstype:"boolean | null,required"`
	CreatedAt       string       `json:"createdAt"`
	// assistant の chat 以外は nil（null で出す）
	Parts PartList `json:"parts" tstype:"Array<Part> | null,required"`
}

// HistLoad は `hist.load` の data。
type HistLoad struct {
	SessionID string `json:"sessionId"`
}

// HistLoadResponse は `hist.load` と `hist.more` の両方の応答。
type HistLoadResponse struct {
	Messages  []HistMessage `json:"messages"`
	OldestSeq *uint64       `json:"oldestSeq" tstype:"number | null,required"`
	HasMore   bool          `json:"hasMore"`
}

// HistMore は `hist.more` の data。
type HistMore struct {
	SessionID string `json:"sessionId"`
	BeforeSeq uint64 `json:"beforeSeq"`
	Limit     uint64 `json:"limit"`
}
