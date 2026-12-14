// Package issues は issue.*（登録したリポジトリの GitHub の Issue を読む）。
//
// 仕様は docs/design/05_api.md「Issue」・01「Issue の閲覧」。GitHub の REST API を呼び、
// 認証はホストのユーザーのもの（GH_TOKEN・GITHUB_TOKEN・gh auth token）をそのまま使う。
// トークンは応答・エラー文言・ログに出さない。
package issues

import (
	"context"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"time"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/host/internal/id"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

const (
	// DefaultBaseURL は GitHub の REST API。
	DefaultBaseURL = "https://api.github.com"
	// RequestTimeout は GitHub への 1 回の要求の期限。
	RequestTimeout = 20 * time.Second
	// PageSize は issue.list の 1 ページの件数。
	PageSize = 30
	// MaxComments は issue.get で返すコメントの上限。
	MaxComments = 100
	// maxPage は issue.list で受け付けるページの上限。
	maxPage = 1000
	// maxBodyBytes は GitHub の応答の上限。
	maxBodyBytes = 16 << 20
	// tokenTimeout は gh auth token の期限。
	tokenTimeout = 5 * time.Second
)

// Service は issue.* を処理する。
type Service struct {
	dc *dispatch.Context

	// BaseURL は GitHub の REST API（テストで差し替える）。
	BaseURL string
	Client  *http.Client
	// Token は GitHub のトークンを返す。無ければ空（認証なしで呼ぶ）。
	Token func(ctx context.Context) string
}

// New は Service を作る。
func New(dc *dispatch.Context) *Service {
	return &Service{
		dc:      dc,
		BaseURL: DefaultBaseURL,
		Client:  &http.Client{Timeout: RequestTimeout},
		Token:   HostToken,
	}
}

// HostToken はホストのユーザーの GitHub のトークンを、GH_TOKEN → GITHUB_TOKEN → `gh auth token` の順に探す。
func HostToken(ctx context.Context) string {
	for _, k := range []string{"GH_TOKEN", "GITHUB_TOKEN"} {
		if v := strings.TrimSpace(os.Getenv(k)); v != "" {
			return v
		}
	}
	gh, err := exec.LookPath("gh")
	if err != nil {
		return ""
	}
	ctx, cancel := context.WithTimeout(ctx, tokenTimeout)
	defer cancel()
	cmd := exec.CommandContext(ctx, gh, "auth", "token", "--hostname", "github.com")
	cmd.Stdin = nil
	cmd.Stderr = nil
	out, err := cmd.Output()
	if err != nil {
		return ""
	}
	return strings.TrimSpace(string(out))
}

// Handle は issue.* を処理する。
func (s *Service) Handle(ctx context.Context, req protocol.Envelope) {
	switch req.Type {
	case "issue.list":
		s.list(ctx, req)
	case "issue.get":
		s.get(ctx, req)
	default:
		s.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "未対応のメッセージ種別です: "+req.Type, nil)
	}
}

// apiError は GitHub の失敗（文言は固定。トークンや応答本文を含めない）。
type apiError struct {
	code protocol.ErrorCode
	msg  string
}

func (e *apiError) Error() string { return e.msg }

func (s *Service) replyErr(req protocol.Envelope, err error) {
	var ae *apiError
	if errors.As(err, &ae) {
		s.dc.ReplyError(req, ae.code, ae.msg, nil)
		return
	}
	s.dc.ReplyError(req, protocol.ErrorCodeInternal, "GitHub から Issue を読めませんでした", nil)
}

// repoOf は repoId のリポジトリの GitHub の owner・名前を返す。
func (s *Service) repoOf(ctx context.Context, repoID string) (owner, name string, err error) {
	if !id.Valid(repoID) {
		return "", "", &apiError{protocol.ErrorCodeInvalidParam, "repoId が不正です"}
	}
	repo, err := s.dc.Store.GetRepo(ctx, repoID)
	if errors.Is(err, store.ErrNotFound) || (err == nil && repo.CloneState != protocol.RepoStatusReady) {
		return "", "", &apiError{protocol.ErrorCodeNotFound, "リポジトリが見つかりません"}
	} else if err != nil {
		return "", "", &apiError{protocol.ErrorCodeInternal, "リポジトリを読めませんでした"}
	}
	owner, name, ok := ParseGitHubRemote(repo.RemoteURL)
	if !ok {
		return "", "", &apiError{protocol.ErrorCodeInvalidParam, "GitHub のリポジトリだけ対応しています"}
	}
	return owner, name, nil
}

func (s *Service) list(ctx context.Context, req protocol.Envelope) {
	var p protocol.IssueList
	if !s.dc.Decode(req, &p) {
		return
	}
	if p.State != protocol.IssueStateOpen && p.State != protocol.IssueStateClosed {
		s.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "state が不正です", nil)
		return
	}
	if p.Page < 1 || p.Page > maxPage {
		s.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "page が不正です", nil)
		return
	}
	owner, name, err := s.repoOf(ctx, p.RepoID)
	if err != nil {
		s.replyErr(req, err)
		return
	}
	q := url.Values{}
	q.Set("state", string(p.State))
	q.Set("sort", "updated")
	q.Set("direction", "desc")
	q.Set("per_page", strconv.Itoa(PageSize))
	q.Set("page", strconv.Itoa(p.Page))
	var raw []ghIssue
	hdr, err := s.fetch(ctx, repoPath(owner, name, "/issues")+"?"+q.Encode(), &raw)
	if err != nil {
		s.replyErr(req, err)
		return
	}
	out := protocol.IssueListResponse{Issues: []protocol.IssueSummary{}, HasMore: hasNext(hdr.Get("Link"))}
	for _, it := range raw {
		if it.PullRequest != nil {
			continue
		}
		out.Issues = append(out.Issues, it.summary())
	}
	s.dc.ReplyOK(req, out)
}

func (s *Service) get(ctx context.Context, req protocol.Envelope) {
	var p protocol.IssueGet
	if !s.dc.Decode(req, &p) {
		return
	}
	if p.Number < 1 {
		s.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "number が不正です", nil)
		return
	}
	owner, name, err := s.repoOf(ctx, p.RepoID)
	if err != nil {
		s.replyErr(req, err)
		return
	}
	base := repoPath(owner, name, "/issues/"+strconv.Itoa(p.Number))
	var it ghIssue
	if _, err := s.fetch(ctx, base, &it); err != nil {
		s.replyErr(req, err)
		return
	}
	if it.PullRequest != nil {
		s.dc.ReplyError(req, protocol.ErrorCodeNotFound, "Issue が見つかりません", nil)
		return
	}
	out := protocol.IssueGetResponse{
		Issue:    protocol.IssueDetail{IssueSummary: it.summary(), Body: it.Body},
		Comments: []protocol.IssueComment{},
	}
	if it.Comments > 0 {
		var cs []ghComment
		q := url.Values{}
		q.Set("per_page", strconv.Itoa(MaxComments))
		q.Set("page", "1")
		hdr, err := s.fetch(ctx, base+"/comments?"+q.Encode(), &cs)
		if err != nil {
			s.replyErr(req, err)
			return
		}
		for _, c := range cs {
			out.Comments = append(out.Comments, protocol.IssueComment{Author: c.User.login(), Body: c.Body, CreatedAt: c.CreatedAt})
		}
		out.CommentsTruncated = hasNext(hdr.Get("Link")) || it.Comments > len(out.Comments)
	}
	s.dc.ReplyOK(req, out)
}

func repoPath(owner, name, rest string) string {
	return "/repos/" + url.PathEscape(owner) + "/" + url.PathEscape(name) + rest
}

// fetch は GET で GitHub の API を呼んで dst に読む。トークンが拒まれたら（401）認証なしで 1 回だけ呼び直す
// （public のリポジトリは古いトークンでも読めるように）。
func (s *Service) fetch(ctx context.Context, path string, dst any) (http.Header, error) {
	token := ""
	if s.Token != nil {
		token = s.Token(ctx)
	}
	hdr, status, body, err := s.do(ctx, path, token)
	if err == nil && status == http.StatusUnauthorized && token != "" {
		hdr, status, body, err = s.do(ctx, path, "")
	}
	if err != nil {
		return nil, err
	}
	if err := statusError(status, hdr); err != nil {
		return nil, err
	}
	if err := json.Unmarshal(body, dst, json.RejectUnknownMembers(false)); err != nil {
		return nil, &apiError{protocol.ErrorCodeInternal, "GitHub の応答を解釈できませんでした"}
	}
	return hdr, nil
}

func (s *Service) do(ctx context.Context, path, token string) (http.Header, int, []byte, error) {
	ctx, cancel := context.WithTimeout(ctx, RequestTimeout)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, strings.TrimRight(s.BaseURL, "/")+path, nil)
	if err != nil {
		return nil, 0, nil, &apiError{protocol.ErrorCodeInternal, "GitHub への要求を作れませんでした"}
	}
	req.Header.Set("Accept", "application/vnd.github+json")
	req.Header.Set("X-GitHub-Api-Version", "2022-11-28")
	req.Header.Set("User-Agent", "remoru")
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	client := s.Client
	if client == nil {
		client = http.DefaultClient
	}
	resp, err := client.Do(req)
	if err != nil {
		if errors.Is(ctx.Err(), context.DeadlineExceeded) {
			return nil, 0, nil, &apiError{protocol.ErrorCodeInternal, "GitHub の応答がタイムアウトしました"}
		}
		return nil, 0, nil, &apiError{protocol.ErrorCodeInternal, "GitHub に接続できませんでした"}
	}
	defer resp.Body.Close()
	body, err := io.ReadAll(io.LimitReader(resp.Body, maxBodyBytes))
	if err != nil {
		return nil, 0, nil, &apiError{protocol.ErrorCodeInternal, "GitHub の応答を読めませんでした"}
	}
	return resp.Header, resp.StatusCode, body, nil
}

func statusError(status int, hdr http.Header) error {
	switch {
	case status >= 200 && status < 300:
		return nil
	case status == http.StatusNotFound:
		return &apiError{protocol.ErrorCodeNotFound, "GitHub でリポジトリか Issue が見つかりません（private のリポジトリはホストで gh auth login が必要です）"}
	case status == http.StatusGone:
		return &apiError{protocol.ErrorCodeNotFound, "このリポジトリは Issue が無効です"}
	case status == http.StatusTooManyRequests || (status == http.StatusForbidden && hdr.Get("X-RateLimit-Remaining") == "0"):
		return &apiError{protocol.ErrorCodeInternal, "GitHub の API の利用上限に達しました。しばらく待つか、ホストで gh auth login してください"}
	case status == http.StatusUnauthorized || status == http.StatusForbidden:
		return &apiError{protocol.ErrorCodeInternal, fmt.Sprintf("GitHub に拒否されました（HTTP %d）", status)}
	default:
		return &apiError{protocol.ErrorCodeInternal, fmt.Sprintf("GitHub から Issue を読めませんでした（HTTP %d）", status)}
	}
}

// hasNext は Link ヘッダに rel="next" があるか。
func hasNext(link string) bool {
	for part := range strings.SplitSeq(link, ",") {
		for attr := range strings.SplitSeq(part, ";") {
			if strings.TrimSpace(attr) == `rel="next"` {
				return true
			}
		}
	}
	return false
}

type ghUser struct {
	Login string `json:"login"`
}

func (u *ghUser) login() string {
	if u == nil || u.Login == "" {
		return "ghost"
	}
	return u.Login
}

type ghIssue struct {
	Number    int     `json:"number"`
	Title     string  `json:"title"`
	State     string  `json:"state"`
	User      *ghUser `json:"user"`
	Body      string  `json:"body"`
	Comments  int     `json:"comments"`
	CreatedAt string  `json:"created_at"`
	UpdatedAt string  `json:"updated_at"`
	HTMLURL   string  `json:"html_url"`
	Labels    []struct {
		Name  string `json:"name"`
		Color string `json:"color"`
	} `json:"labels"`
	PullRequest *struct{} `json:"pull_request"`
}

func (it ghIssue) summary() protocol.IssueSummary {
	state := protocol.IssueStateOpen
	if it.State == string(protocol.IssueStateClosed) {
		state = protocol.IssueStateClosed
	}
	labels := make([]protocol.IssueLabel, 0, len(it.Labels))
	for _, l := range it.Labels {
		labels = append(labels, protocol.IssueLabel{Name: l.Name, Color: validColor(l.Color)})
	}
	return protocol.IssueSummary{
		Number: it.Number, Title: it.Title, State: state, Author: it.User.login(), Labels: labels,
		Comments: it.Comments, CreatedAt: it.CreatedAt, UpdatedAt: it.UpdatedAt, URL: it.HTMLURL,
	}
}

// validColor は 6 桁の 16 進だけを通す（Web がそのまま色に使うため）。ほかは空。
func validColor(c string) string {
	if len(c) != 6 {
		return ""
	}
	for _, r := range c {
		if !(r >= '0' && r <= '9' || r >= 'a' && r <= 'f' || r >= 'A' && r <= 'F') {
			return ""
		}
	}
	return strings.ToLower(c)
}

type ghComment struct {
	User      *ghUser `json:"user"`
	Body      string  `json:"body"`
	CreatedAt string  `json:"created_at"`
}

// ParseGitHubRemote は github.com の remote URL から owner と名前を取る。
// 受け付けるのは https://github.com/o/r・ssh://git@github.com[:port]/o/r・git@github.com:o/r（末尾の .git・/ は外す）。
func ParseGitHubRemote(remote string) (owner, name string, ok bool) {
	remote = strings.TrimSpace(remote)
	var host, path string
	if strings.Contains(remote, "://") {
		u, err := url.Parse(remote)
		if err != nil || (u.Scheme != "https" && u.Scheme != "ssh") {
			return "", "", false
		}
		host, path = u.Hostname(), u.Path
	} else {
		// scp 形式 user@host:path
		at := strings.Index(remote, "@")
		colon := strings.Index(remote, ":")
		if at < 0 || colon < at {
			return "", "", false
		}
		host, path = remote[at+1:colon], remote[colon+1:]
	}
	if !strings.EqualFold(host, "github.com") {
		return "", "", false
	}
	path = strings.Trim(path, "/")
	path = strings.TrimSuffix(path, ".git")
	parts := strings.Split(path, "/")
	if len(parts) != 2 || !validSegment(parts[0]) || !validSegment(parts[1]) {
		return "", "", false
	}
	return parts[0], parts[1], true
}

func validSegment(s string) bool {
	if s == "" || s == "." || s == ".." || len(s) > 100 {
		return false
	}
	for _, r := range s {
		if !(r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9' || r == '-' || r == '_' || r == '.') {
			return false
		}
	}
	return true
}
