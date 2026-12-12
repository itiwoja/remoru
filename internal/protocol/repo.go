package protocol

// 05「リポジトリ・ワークツリー」のメッセージの data。

// RepoStatus はリポジトリの状態（04 の `clone_state` と同じ）。
type RepoStatus string

const (
	RepoStatusCloning RepoStatus = "cloning"
	RepoStatusReady   RepoStatus = "ready"
	RepoStatusFailed  RepoStatus = "failed"
)

// RepoInfo は `repo.list` の応答に入るリポジトリ1件。`repo.changed` の `repos[]` も同じ形。
type RepoInfo struct {
	RepoID        string      `json:"repoId"`
	Name          string      `json:"name"`
	DefaultBranch string      `json:"defaultBranch"`
	Harness       HarnessKind `json:"harness"`
	Status        RepoStatus  `json:"status"`
}

// RepoListResponse は `repo.list` の応答の data。
type RepoListResponse struct {
	Repos []RepoInfo `json:"repos"`
}

// RepoAdd は `repo.add` の data。
type RepoAdd struct {
	URL     string      `json:"url"`
	Harness HarnessKind `json:"harness"`
}

// RepoAddResponse は `repo.add` の応答の data。
type RepoAddResponse struct {
	RepoID string     `json:"repoId"`
	Status RepoStatus `json:"status"`
}

// ClonePhase は `repo.cloneProgress` の `phase`。
type ClonePhase string

const (
	ClonePhaseConnecting ClonePhase = "connecting"
	ClonePhaseReceiving  ClonePhase = "receiving"
	ClonePhaseCheckout   ClonePhase = "checkout"
	ClonePhaseDone       ClonePhase = "done"
)

// RepoCloneProgress は `repo.cloneProgress` の data。
type RepoCloneProgress struct {
	RepoID        string     `json:"repoId"`
	Phase         ClonePhase `json:"phase"`
	ReceivedBytes uint64     `json:"receivedBytes"`
	// なければ null
	Message *string `json:"message" tstype:"string | null,required"`
}

// RepoChanged は `repo.changed` の data。
type RepoChanged struct {
	Repos []RepoInfo `json:"repos"`
}

// RepoSetHarness は `repo.setHarness` の data。
type RepoSetHarness struct {
	RepoID  string      `json:"repoId"`
	Harness HarnessKind `json:"harness"`
}

// RepoDelete は `repo.delete` の data。
type RepoDelete struct {
	RepoID string `json:"repoId"`
}

// TreeList は `tree.list` の data。
type TreeList struct {
	RepoID string `json:"repoId"`
}

// WorktreeInfo は `tree.list` の応答に入るワークツリー1件。
type WorktreeInfo struct {
	Branch string `json:"branch"`
	IsMain bool   `json:"isMain"`
	// メインワークツリー（セッションが無い）ときは null
	SessionID *string `json:"sessionId" tstype:"string | null,required"`
}

// TreeListResponse は `tree.list` の応答の data。
type TreeListResponse struct {
	Worktrees []WorktreeInfo `json:"worktrees"`
}

// TreeCreate は `tree.create` の data。
type TreeCreate struct {
	RepoID     string `json:"repoId"`
	Branch     string `json:"branch"`
	BaseBranch string `json:"baseBranch"`
}

// TreeDelete は `tree.delete` の data。
type TreeDelete struct {
	SessionID string `json:"sessionId"`
}
