package protocol

// 05「ファイル・履歴」のファイル系メッセージの data。

// EntryKind は `file.list` の応答の `entries[]` の `kind`。
type EntryKind string

const (
	EntryKindFile EntryKind = "file"
	EntryKindDir  EntryKind = "dir"
)

// FileEntry は `file.list` の応答の `entries[]` の1項目。
type FileEntry struct {
	Name string    `json:"name"`
	Kind EntryKind `json:"kind"`
}

// FileList は `file.list` の data。
type FileList struct {
	SessionID string `json:"sessionId"`
	Path      string `json:"path"`
}

// FileListResponse は `file.list` の応答。
type FileListResponse struct {
	Entries []FileEntry `json:"entries"`
}

// FileRead は `file.read` の data。
type FileRead struct {
	SessionID string `json:"sessionId"`
	Path      string `json:"path"`
}

// FileReadResponse は `file.read` の応答。`rev` は内容の SHA-256（16進）。
type FileReadResponse struct {
	Path    string `json:"path"`
	Rev     string `json:"rev"`
	Content string `json:"content"`
}

// FileSave は `file.save` の data。
type FileSave struct {
	SessionID string `json:"sessionId"`
	Path      string `json:"path"`
	BaseRev   string `json:"baseRev"`
	Content   string `json:"content"`
}

// FileChange は `file.changed` の `changes[]` の1項目。
type FileChange struct {
	Path string `json:"path"`
	Rev  string `json:"rev"`
}

// FileChanged は `file.changed` の data。ジャーナルに残る。
type FileChanged struct {
	SessionID string       `json:"sessionId"`
	Changes   []FileChange `json:"changes"`
}
