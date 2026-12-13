package protocol

import (
	"encoding/json/v2"
	"fmt"
)

// AI の応答のパート。`chat.chunk` の `part` と `hist.load` の `messages[].parts[]` で
// 同じ形を使う。仕様は docs/design/04_data.md「パート」。
//
// JSON では `kind` で形が変わる判別共用体なので、TS の定義は tygo.yaml の frontmatter に手で書く。

// ToolState は tool パートの状態。`state` が変わったら同じ `toolId` のパートを上書きする。
type ToolState string

const (
	ToolStateRunning ToolState = "running"
	ToolStateDone    ToolState = "done"
	ToolStateFailed  ToolState = "failed"
)

// PartKind はパートの種類。
type PartKind string

const (
	// 本文の追加分
	PartKindText PartKind = "text"
	// 作業の行。同じ `toolId` は上書き
	PartKindTool PartKind = "tool"
	// 編集したファイルのカード
	PartKindFileEdit PartKind = "file_edit"
	// 会話の要約の区切り
	PartKindCompaction PartKind = "compaction"
)

// CompactionReason は要約したわけ。
type CompactionReason string

const (
	// ユーザーが求めた（chat.compact）
	CompactionManual CompactionReason = "manual"
	// 文脈の上限の手前で Pi が自分から
	CompactionThreshold CompactionReason = "threshold"
	// 文脈があふれて Pi が自分から
	CompactionOverflow CompactionReason = "overflow"
)

// Part は AI の応答のパート。Kind に合うフィールドだけを使う。
type Part struct {
	Kind PartKind
	// text
	Text string
	// tool
	ToolID  string
	Name    string
	Summary string
	State   ToolState
	// file_edit
	Path    string
	Added   uint64
	Removed uint64
	// compaction（本文は Summary に入れる）
	Reason       CompactionReason
	TokensBefore *uint64
	TokensAfter  *uint64
}

type textPart struct {
	Kind PartKind `json:"kind"`
	Text string   `json:"text"`
}

type toolPart struct {
	Kind    PartKind  `json:"kind"`
	ToolID  string    `json:"toolId"`
	Name    string    `json:"name"`
	Summary string    `json:"summary"`
	State   ToolState `json:"state"`
}

type fileEditPart struct {
	Kind    PartKind `json:"kind"`
	Path    string   `json:"path"`
	Added   uint64   `json:"added"`
	Removed uint64   `json:"removed"`
}

type compactionPart struct {
	Kind         PartKind         `json:"kind"`
	Reason       CompactionReason `json:"reason"`
	Summary      string           `json:"summary"`
	TokensBefore *uint64          `json:"tokensBefore"`
	TokensAfter  *uint64          `json:"tokensAfter"`
}

// MarshalJSON は Kind に合うフィールドだけを書く。
func (p Part) MarshalJSON() ([]byte, error) {
	switch p.Kind {
	case PartKindText:
		return json.Marshal(textPart{p.Kind, p.Text})
	case PartKindTool:
		return json.Marshal(toolPart{p.Kind, p.ToolID, p.Name, p.Summary, p.State})
	case PartKindFileEdit:
		return json.Marshal(fileEditPart{p.Kind, p.Path, p.Added, p.Removed})
	case PartKindCompaction:
		return json.Marshal(compactionPart{p.Kind, p.Reason, p.Summary, p.TokensBefore, p.TokensAfter})
	}
	return nil, fmt.Errorf("protocol: unknown part kind %q", p.Kind)
}

// UnmarshalJSON は `kind` を見て読む。知らない `kind` はエラーにする。
func (p *Part) UnmarshalJSON(b []byte) error {
	var head struct {
		Kind PartKind `json:"kind"`
	}
	if err := json.Unmarshal(b, &head, json.RejectUnknownMembers(false)); err != nil {
		return err
	}
	switch head.Kind {
	case PartKindText:
		var v textPart
		if err := json.Unmarshal(b, &v); err != nil {
			return err
		}
		*p = Part{Kind: v.Kind, Text: v.Text}
	case PartKindTool:
		var v toolPart
		if err := json.Unmarshal(b, &v); err != nil {
			return err
		}
		*p = Part{Kind: v.Kind, ToolID: v.ToolID, Name: v.Name, Summary: v.Summary, State: v.State}
	case PartKindFileEdit:
		var v fileEditPart
		if err := json.Unmarshal(b, &v); err != nil {
			return err
		}
		*p = Part{Kind: v.Kind, Path: v.Path, Added: v.Added, Removed: v.Removed}
	case PartKindCompaction:
		var v compactionPart
		if err := json.Unmarshal(b, &v); err != nil {
			return err
		}
		*p = Part{Kind: v.Kind, Reason: v.Reason, Summary: v.Summary, TokensBefore: v.TokensBefore, TokensAfter: v.TokensAfter}
	default:
		return fmt.Errorf("protocol: unknown part kind %q", head.Kind)
	}
	return nil
}

// PartList はパートの列。ほかのスライスと違い、nil は [] ではなく null で出す
// （HistMessage.Parts は assistant の chat だけに付き、それ以外は null）。
type PartList []Part

// MarshalJSON は nil を null で出す。
func (l PartList) MarshalJSON() ([]byte, error) {
	if l == nil {
		return []byte("null"), nil
	}
	return json.Marshal([]Part(l))
}
