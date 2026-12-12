package protocol

import "encoding/json/jsontext"

// ProtocolVersion はプロトコルの版。エンベロープの `v`。
const ProtocolVersion = 1

// Envelope はすべてのメッセージを包むエンベロープ。
type Envelope struct {
	V uint32 `json:"v"`
	// 送る側が振る ID。`c-` / `h-` ＋連番
	ID string `json:"id"`
	// `ドメイン.動詞`
	Type string `json:"type"`
	// 応答なら元のリクエストの `id`
	Ref *string `json:"ref" tstype:"string | null,required"`
	// ジャーナルに残すイベントにだけ付く通し番号
	Seq   *uint64        `json:"seq" tstype:"number | null,required"`
	Data  jsontext.Value `json:"data" tstype:"unknown"`
	Error *ErrorBody     `json:"error" tstype:"ErrorBody | null,required"`
}

// ErrorBody はエラーの中身。
type ErrorBody struct {
	Code    ErrorCode `json:"code"`
	Message string    `json:"message"`
	// エラーコードごとの形（ErrorDetails）。無ければ null
	Details jsontext.Value `json:"details" tstype:"ErrorDetails | null,required"`
}

// FileConflictDetails は `FILE_CONFLICT` の `details`。
type FileConflictDetails struct {
	CurrentRev     string `json:"currentRev"`
	CurrentContent string `json:"currentContent"`
}

// SessionExistsDetails は `SESSION_EXISTS` の `details`。
type SessionExistsDetails struct {
	SessionID string `json:"sessionId"`
}

// CloneFailedDetails は `CLONE_FAILED` の `details`。
type CloneFailedDetails struct {
	Reason string `json:"reason"`
}

// ErrorCode はエラーコード。
type ErrorCode string

const (
	ErrorCodeAuthFailed              ErrorCode = "AUTH_FAILED"
	ErrorCodeProtocolVersionMismatch ErrorCode = "PROTOCOL_VERSION_MISMATCH"
	ErrorCodeSuperseded              ErrorCode = "SUPERSEDED"
	ErrorCodeInvalidParam            ErrorCode = "INVALID_PARAM"
	ErrorCodeNotFound                ErrorCode = "NOT_FOUND"
	ErrorCodeCloneFailed             ErrorCode = "CLONE_FAILED"
	ErrorCodeHarnessNotSignedIn      ErrorCode = "HARNESS_NOT_SIGNED_IN"
	ErrorCodeHarnessUnavailable      ErrorCode = "HARNESS_UNAVAILABLE"
	ErrorCodeFileConflict            ErrorCode = "FILE_CONFLICT"
	ErrorCodeSessionExists           ErrorCode = "SESSION_EXISTS"
	ErrorCodeSeqTooOld               ErrorCode = "SEQ_TOO_OLD"
	ErrorCodeInternal                ErrorCode = "INTERNAL"
)

// HarnessKind はハーネスの種類。既定は Pi。
type HarnessKind string

const (
	HarnessKindPi         HarnessKind = "pi"
	HarnessKindOpencode   HarnessKind = "opencode"
	HarnessKindClaudeCode HarnessKind = "claude-code"
)
