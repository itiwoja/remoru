package protocol

// HarnessKind はハーネスの種類。Pi・Claude Code・Antigravity。
type HarnessKind string

const (
	HarnessKindPi          HarnessKind = "pi"
	HarnessKindClaudeCode  HarnessKind = "claude-code"
	HarnessKindAntigravity HarnessKind = "antigravity"
)
