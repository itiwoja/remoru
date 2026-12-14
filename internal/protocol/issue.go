package protocol

// 05「Issue」のメッセージの data。

// IssueState は Issue の状態。
type IssueState string

const (
	IssueStateOpen   IssueState = "open"
	IssueStateClosed IssueState = "closed"
)

// IssueList は `issue.list` の data。
type IssueList struct {
	RepoID string     `json:"repoId"`
	State  IssueState `json:"state"`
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
	Number int        `json:"number"`
	Title  string     `json:"title"`
	State  IssueState `json:"state"`
	// ログイン名。消えたアカウントは "ghost"
	Author string       `json:"author"`
	Labels []IssueLabel `json:"labels"`
	// コメント数
	Comments  int    `json:"comments"`
	CreatedAt string `json:"createdAt"`
	UpdatedAt string `json:"updatedAt"`
	// GitHub のページ
	URL string `json:"url"`
}

// IssueListResponse は `issue.list` の応答の data。
type IssueListResponse struct {
	Issues  []IssueSummary `json:"issues"`
	HasMore bool           `json:"hasMore"`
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
}
