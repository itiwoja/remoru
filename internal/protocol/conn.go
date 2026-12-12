package protocol

// 05「接続」のメッセージの data。
//
// `conn.deny` は data を持たずエラーだけを送るので、型は無い。
// `conn.resync.event` は抜けていたイベントを元の `type`・`seq` のままエンベロープごと
// 送るので、これも個別の data 型は無い。

// ClientOs は `conn.hello` の `clientOs`。
type ClientOs string

const (
	ClientOsWindows ClientOs = "windows"
	ClientOsLinux   ClientOs = "linux"
	ClientOsWeb     ClientOs = "web"
)

// ConnHello は `conn.hello` の data。接続して 10 秒以内に最初に送る。
type ConnHello struct {
	Token         string   `json:"token"`
	ClientVersion string   `json:"clientVersion"`
	ClientOs      ClientOs `json:"clientOs"`
	// Web のときだけ。任意
	UserAgent *string `json:"userAgent" tstype:"string | null,required"`
}

// RunKind は実行の種類。
type RunKind string

const (
	RunKindChat  RunKind = "chat"
	RunKindShell RunKind = "shell"
)

// ActiveRun は `conn.welcome` の `activeRuns[]` の1件。切断中も動いている実行。
type ActiveRun struct {
	RunID     string  `json:"runId"`
	SessionID string  `json:"sessionId"`
	Kind      RunKind `json:"kind"`
}

// ConnWelcome は `conn.welcome` の data。
type ConnWelcome struct {
	HostVersion string `json:"hostVersion"`
	CurrentSeq  uint64 `json:"currentSeq"`
	// 使えるハーネス
	Capabilities []HarnessKind `json:"capabilities"`
	ActiveRuns   []ActiveRun   `json:"activeRuns"`
}

// HostStatus は `host.status` の data。
type HostStatus struct {
	// 稼働時間（秒）
	UptimeSec uint64 `json:"uptimeSec"`
	// 実行中の数
	ActiveRuns uint64 `json:"activeRuns"`
	// 接続中のクライアントの台数
	Clients uint64 `json:"clients"`
}

// ConnResync は `conn.resync` の data。
type ConnResync struct {
	LastSeq uint64 `json:"lastSeq"`
}
