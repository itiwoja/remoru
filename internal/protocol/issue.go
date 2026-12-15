package protocol

// 05「Issue」のメッセージの data。

// IssueState は Issue の状態。
type IssueState string

const (
	IssueStateOpen   IssueState = "open"
	IssueStateClosed IssueState = "closed"
)

// IssueKind は Issue かプルリクエストか。
type IssueKind string

const (
	IssueKindIssue IssueKind = "issue"
	IssueKindPull  IssueKind = "pull"
)

// IssueList は `issue.list` の data。
type IssueList struct {
	// 空なら GitHub の登録済みリポジトリすべて
	RepoIDs []string `json:"repoIds"`
	// 空なら issue
	Kind  IssueKind  `json:"kind"`
	State IssueState `json:"state"`
	// true ならホストの GitHub のアカウントに割り当てられたものだけ
	AssignedToMe bool `json:"assignedToMe"`
	// 1 から
	Page int `json:"page"`
}

// IssueLabel は Issue のラベル。
type IssueLabel struct {
	Name string `json:"name"`
	// 6 桁の 16 進（`#` なし）
	Color string `json:"color"`
}

// IssueSummary は `issue.list` の応答に入る Issue 1 件。
type IssueSummary struct {
	RepoID string     `json:"repoId"`
	Kind   IssueKind  `json:"kind"`
	Number int        `json:"number"`
	Title  string     `json:"title"`
	State  IssueState `json:"state"`
	// ログイン名。消えたアカウントは "ghost"
	Author string `json:"author"`
	// 担当者のログイン名
	Assignees []string     `json:"assignees"`
	Labels    []IssueLabel `json:"labels"`
	// コメント数
	Comments  int    `json:"comments"`
	CreatedAt string `json:"createdAt"`
	UpdatedAt string `json:"updatedAt"`
	// GitHub のページ
	URL string `json:"url"`
}

// IssueListResponse は `issue.list` の応答の data。
type IssueListResponse struct {
	Issues []IssueSummary `json:"issues"`
	// 条件に合う件数
	TotalCount int  `json:"totalCount"`
	HasMore    bool `json:"hasMore"`
}

// IssueGet は `issue.get` の data。
type IssueGet struct {
	RepoID string `json:"repoId"`
	Number int    `json:"number"`
}

// IssueDetail は `issue.get` の応答の `issue`。
type IssueDetail struct {
	IssueSummary `tstype:",extends"`
	// Markdown
	Body string `json:"body"`
}

// IssueComment は Issue のコメント 1 件。
type IssueComment struct {
	Author    string `json:"author"`
	Body      string `json:"body"`
	CreatedAt string `json:"createdAt"`
}

// IssueGetResponse は `issue.get` の応答の data。
type IssueGetResponse struct {
	Issue    IssueDetail    `json:"issue"`
	Comments []IssueComment `json:"comments"`
	// コメントが上限を超えて省いたとき true
	CommentsTruncated bool `json:"commentsTruncated"`
	// プルリクエストのときだけ。Issue なら null
	Pull *PullDetail `json:"pull" tstype:"PullDetail | null,required"`
}

// PullFile はプルリクエストで変わったファイル 1 件。
type PullFile struct {
	Path string `json:"path"`
	// added / removed / modified / renamed など（GitHub の status）
	Status    string `json:"status"`
	Additions int    `json:"additions"`
	Deletions int    `json:"deletions"`
	// unified diff の hunk。バイナリや大きすぎて GitHub が省いたときは空
	Patch string `json:"patch"`
}

// PullReviewState はレビューの結果。
type PullReviewState string

const (
	PullReviewStateApproved         PullReviewState = "approved"
	PullReviewStateChangesRequested PullReviewState = "changes_requested"
	PullReviewStateCommented        PullReviewState = "commented"
	PullReviewStateDismissed        PullReviewState = "dismissed"
)

// PullReview はプルリクエストのレビュー 1 件。
type PullReview struct {
	Author      string          `json:"author"`
	State       PullReviewState `json:"state"`
	Body        string          `json:"body"`
	SubmittedAt string          `json:"submittedAt"`
}

// PullDetail は `issue.get` の応答の `pull`。
type PullDetail struct {
	// 取り込み先と元のブランチ（元が fork なら "owner:branch"）
	Base   string `json:"base"`
	Head   string `json:"head"`
	Draft  bool   `json:"draft"`
	Merged bool   `json:"merged"`
	// ほかの人にレビューを頼んでいるログイン名
	RequestedReviewers []string   `json:"requestedReviewers"`
	Additions          int        `json:"additions"`
	Deletions          int        `json:"deletions"`
	ChangedFiles       int        `json:"changedFiles"`
	Files              []PullFile `json:"files"`
	// ファイルが上限を超えて省いたとき true
	FilesTruncated bool `json:"filesTruncated"`
	// 古い順。本文が空の COMMENTED（行へのコメントだけ）は省く
	Reviews []PullReview `json:"reviews"`
}

// IssueCreate は `issue.create` の data。
type IssueCreate struct {
	RepoID string `json:"repoId"`
	Title  string `json:"title"`
	// Markdown
	Body string `json:"body"`
}

// IssueCreateResponse は `issue.create` の応答の data。
type IssueCreateResponse struct {
	Issue IssueSummary `json:"issue"`
}

// IssueCommentCreate は `issue.comment` の data。
type IssueCommentCreate struct {
	RepoID string `json:"repoId"`
	Number int    `json:"number"`
	Body   string `json:"body"`
}

// IssueCommentResponse は `issue.comment` の応答の data。
type IssueCommentResponse struct {
	Comment IssueComment `json:"comment"`
}

// IssueAssignable は `issue.assignable` の data。
type IssueAssignable struct {
	RepoID string `json:"repoId"`
}

// IssueAssignableResponse は `issue.assignable` の応答の data。
type IssueAssignableResponse struct {
	// 担当にできるログイン名（最大 100）
	Logins []string `json:"logins"`
}

// IssueSetAssignees は `issue.setAssignees` の data。
type IssueSetAssignees struct {
	RepoID string `json:"repoId"`
	Number int    `json:"number"`
	// 新しい担当者の全員（空なら外す）
	Assignees []string `json:"assignees"`
}

// IssueSetAssigneesResponse は `issue.setAssignees` の応答の data。
type IssueSetAssigneesResponse struct {
	Assignees []string `json:"assignees"`
}
