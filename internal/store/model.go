package store

import (
	"encoding/json/jsontext"

	"github.com/itiwoja/remoru/internal/protocol"
)

const (
	// ShellChunkSize はシェル出力の 1 チャンクの大きさ。
	ShellChunkSize = 64 * 1024
	// ShellMaxChunks は 1 メッセージに残すシェル出力のチャンク数（10MB）。
	ShellMaxChunks = 160
	// JournalRetentionMs はジャーナルを残す期間（7 日）。
	JournalRetentionMs int64 = 7 * 24 * 60 * 60 * 1000
	// DefaultMessagePageLimit はスレッドの初期表示で読む件数。
	DefaultMessagePageLimit = 500
)

// 設定の名前（config.name）。
const (
	CfgReposRoot      = "repos_root"
	CfgDefaultHarness = "default_harness"
	CfgInstallDone    = "install_done"
)

// Repo は repos の 1 行。
type Repo struct {
	ID             string
	Name           string
	RemoteURL      string
	Path           string // メインワークツリーのパス
	DefaultHarness protocol.HarnessKind
	CloneState     protocol.RepoStatus
	CreatedAt      int64
}

// Session は sessions の 1 行（ワークツリーとセッション）。
type Session struct {
	ID           string
	RepoID       string
	Branch       string
	WorktreePath string
	LastSeq      uint64
	// ハーネスごとの会話 ID
	HarnessSessions  map[protocol.HarnessKind]string
	RewindGeneration uint64
	CreatedAt        int64
	LastActivityAt   int64
}

// Message は messages の 1 行。
type Message struct {
	SessionID       string
	Seq             uint64
	Role            protocol.HistRole
	Kind            protocol.HistKind
	Content         string
	Harness         *protocol.HarnessKind
	Model           *string
	Effort          *string
	Status          protocol.HistStatus
	ExitCode        *int64
	OutputBytes     *uint64
	OutputTruncated *bool
	CreatedAt       int64
}

// NewMessage は追加するメッセージ。seq はストアが振る。
type NewMessage struct {
	Role      protocol.HistRole
	Kind      protocol.HistKind
	Content   string
	Harness   *protocol.HarnessKind
	Model     *string
	Effort    *string
	Status    protocol.HistStatus
	ExitCode  *int64
	CreatedAt int64
}

// MessagePage はメッセージの 1 ページ。Messages は seq の昇順。
type MessagePage struct {
	Messages  []Message
	OldestSeq *uint64
	HasMore   bool
}

// PartEntry はパート 1 件と番号。
type PartEntry struct {
	PartNo uint64
	Part   protocol.Part
}

// ShellChunk はシェル出力のチャンク 1 件。
type ShellChunk struct {
	ChunkNo uint64
	Data    []byte
}

// ShellOutputStats はシェル出力を追記した後の状態。
type ShellOutputStats struct {
	TotalBytes    uint64 // 消したチャンクも含む累計
	RetainedBytes uint64
	ChunkCount    int
	EvictedChunks int
	Truncated     bool
}

// JournalEntry はジャーナルの 1 件。
type JournalEntry struct {
	Seq       uint64
	Type      string
	Data      jsontext.Value
	CreatedAt int64
}

// Resync は conn.resync で返すもの。TooOld なら欠けがあり、イベントは送れない。
type Resync struct {
	Events          []JournalEntry
	TooOld          bool
	CurrentSeq      uint64
	OldestAvailable *uint64
}

// HostConfig は config の既知の名前を読んだもの。
type HostConfig struct {
	ReposRoot      *string
	DefaultHarness protocol.HarnessKind
	InstallDone    bool
}
