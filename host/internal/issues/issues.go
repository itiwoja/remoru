// Package issues は issue.*（登録したリポジトリの GitHub の Issue とプルリクエストを読み、Issue に書き込む）。
//
// 仕様は docs/design/05_api.md「Issue」・01「Issue とプルリクエスト」。GitHub の REST API を呼び（一覧はリポジトリを
// またいで絞り込めるよう検索 API）、
// 認証はホストのユーザーのもの（GH_TOKEN・GITHUB_TOKEN・gh auth token）をそのまま使う。
// トークンは応答・エラー文言・ログに出さない。
package issues

import (
	"bytes"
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
	"unicode/utf8"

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
	// MaxFiles は issue.get でプルリクエストの変わったファイルを返す上限。
	MaxFiles = 100
	// MaxReviews は issue.get で返すレビューの上限。
	MaxReviews = 100
	// MaxAssignable は issue.assignable で返す担当の候補の上限。
	MaxAssignable = 100
	// MaxTitleRunes は Issue のタイトルの上限（GitHub は 256 文字）。
	MaxTitleRunes = 256
	// MaxBodyRunes は本文・コメント・レビューの上限（GitHub は 65536 文字）。
	MaxBodyRunes = 65536
	// maxAssignees は担当者の上限（GitHub は 10 人）。
	maxAssignees = 10
	// maxPage は issue.list で受け付けるページの上限（GitHub の検索は 1000 件まで）。
	maxPage = 1000 / PageSize
	// maxBodyBytes は GitHub の応答の上限。
	maxBodyBytes = 16 << 20
	// maxRepos は issue.list の repoIds の上限。
	maxRepos = 100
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
	case "issue.create":
		s.create(ctx, req)
	case "issue.comment":
		s.comment(ctx, req)
	case "issue.assignable":
		s.assignable(ctx, req)
	case "issue.setAssignees":
		s.setAssignees(ctx, req)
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

// ghRepo は GitHub のリポジトリと、それを指す登録済みのリポジトリ。
type ghRepo struct {
	repoID, owner, name string
}

func (r ghRepo) key() string { return strings.ToLower(r.owner + "/" + r.name) }

// repoOf は repoId のリポジトリの GitHub の owner・名前を返す。
func (s *Service) repoOf(ctx context.Context, repoID string) (ghRepo, error) {
	if !id.Valid(repoID) {
		return ghRepo{}, &apiError{protocol.ErrorCodeInvalidParam, "repoId が不正です"}
	}
	repo, err := s.dc.Store.GetRepo(ctx, repoID)
	if errors.Is(err, store.ErrNotFound) || (err == nil && repo.CloneState != protocol.RepoStatusReady) {
		return ghRepo{}, &apiError{protocol.ErrorCodeNotFound, "リポジトリが見つかりません"}
	} else if err != nil {
		return ghRepo{}, &apiError{protocol.ErrorCodeInternal, "リポジトリを読めませんでした"}
	}
	owner, name, ok := ParseGitHubRemote(repo.RemoteURL)
	if !ok {
		return ghRepo{}, &apiError{protocol.ErrorCodeInvalidParam, "GitHub のリポジトリだけ対応しています"}
	}
	return ghRepo{repoID: repo.ID, owner: owner, name: name}, nil
}

// targets は issue.list の対象。repoIDs が空なら、clone 済みの GitHub のリポジトリすべて。
// 同じ GitHub のリポジトリを指すものは先に登録したほうにまとめる。
func (s *Service) targets(ctx context.Context, repoIDs []string) ([]ghRepo, error) {
	var out []ghRepo
	seen := map[string]bool{}
	add := func(r ghRepo) {
		if !seen[r.key()] {
			seen[r.key()] = true
			out = append(out, r)
		}
	}
	if len(repoIDs) == 0 {
		repos, err := s.dc.Store.ListRepos(ctx)
		if err != nil {
			return nil, &apiError{protocol.ErrorCodeInternal, "リポジトリを読めませんでした"}
		}
		for _, r := range repos {
			if r.CloneState != protocol.RepoStatusReady {
				continue
			}
			if owner, name, ok := ParseGitHubRemote(r.RemoteURL); ok {
				add(ghRepo{repoID: r.ID, owner: owner, name: name})
			}
		}
		if len(out) == 0 {
			return nil, &apiError{protocol.ErrorCodeInvalidParam, "GitHub のリポジトリが登録されていません"}
		}
		return out, nil
	}
	if len(repoIDs) > maxRepos {
		return nil, &apiError{protocol.ErrorCodeInvalidParam, "repoIds が多すぎます"}
	}
	for _, rid := range repoIDs {
		r, err := s.repoOf(ctx, rid)
		if err != nil {
			return nil, err
		}
		add(r)
	}
	return out, nil
}

func (s *Service) list(ctx context.Context, req protocol.Envelope) {
	var p protocol.IssueList
	if !s.dc.Decode(req, &p) {
		return
	}
	if p.Kind == "" {
		p.Kind = protocol.IssueKindIssue
	}
	if p.Kind != protocol.IssueKindIssue && p.Kind != protocol.IssueKindPull {
		s.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "kind が不正です", nil)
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
	repos, err := s.targets(ctx, p.RepoIDs)
	if err != nil {
		s.replyErr(req, err)
		return
	}
	token := s.token(ctx)
	if p.AssignedToMe && token == "" {
		s.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "自分のもので絞るには、ホストで gh auth login が必要です", nil)
		return
	}
	terms := []string{"is:" + string(p.Kind), "state:" + string(p.State)}
	if p.AssignedToMe {
		terms = append(terms, "assignee:@me")
	}
	byKey := map[string]string{}
	for _, r := range repos {
		terms = append(terms, "repo:"+r.owner+"/"+r.name)
		byKey[r.key()] = r.repoID
	}
	q := url.Values{}
	q.Set("q", strings.Join(terms, " "))
	q.Set("sort", "updated")
	q.Set("order", "desc")
	q.Set("per_page", strconv.Itoa(PageSize))
	q.Set("page", strconv.Itoa(p.Page))
	var raw struct {
		TotalCount int       `json:"total_count"`
		Items      []ghIssue `json:"items"`
	}
	hdr, err := s.fetch(ctx, "/search/issues?"+q.Encode(), token, &raw)
	if err != nil {
		s.replyErr(req, err)
		return
	}
	out := protocol.IssueListResponse{Issues: []protocol.IssueSummary{}, TotalCount: raw.TotalCount, HasMore: hasNext(hdr.Get("Link"))}
	for _, it := range raw.Items {
		repoID, ok := byKey[repoKeyOfAPIURL(it.RepositoryURL)]
		if (it.PullRequest != nil) != (p.Kind == protocol.IssueKindPull) || !ok {
			continue
		}
		out.Issues = append(out.Issues, it.summary(repoID))
	}
	s.dc.ReplyOK(req, out)
}

// repoKeyOfAPIURL は検索の結果の repository_url（https://api.github.com/repos/o/r）から "o/r"（小文字）を取る。
func repoKeyOfAPIURL(u string) string {
	i := strings.LastIndex(u, "/repos/")
	if i < 0 {
		return ""
	}
	return strings.ToLower(u[i+len("/repos/"):])
}

func (s *Service) token(ctx context.Context) string {
	if s.Token == nil {
		return ""
	}
	return s.Token(ctx)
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
	repo, err := s.repoOf(ctx, p.RepoID)
	if err != nil {
		s.replyErr(req, err)
		return
	}
	token := s.token(ctx)
	base := repoPath(repo.owner, repo.name, "/issues/"+strconv.Itoa(p.Number))
	var it ghIssue
	if _, err := s.fetch(ctx, base, token, &it); err != nil {
		s.replyErr(req, err)
		return
	}
	out := protocol.IssueGetResponse{
		Issue:    protocol.IssueDetail{IssueSummary: it.summary(repo.repoID), Body: it.Body},
		Comments: []protocol.IssueComment{},
	}
	if it.Comments > 0 {
		var cs []ghComment
		q := url.Values{}
		q.Set("per_page", strconv.Itoa(MaxComments))
		q.Set("page", "1")
		hdr, err := s.fetch(ctx, base+"/comments?"+q.Encode(), token, &cs)
		if err != nil {
			s.replyErr(req, err)
			return
		}
		for _, c := range cs {
			out.Comments = append(out.Comments, protocol.IssueComment{Author: c.User.login(), Body: c.Body, CreatedAt: c.CreatedAt})
		}
		out.CommentsTruncated = hasNext(hdr.Get("Link")) || it.Comments > len(out.Comments)
	}
	if it.PullRequest != nil {
		pull, err := s.pullDetail(ctx, repo, p.Number, token)
		if err != nil {
			s.replyErr(req, err)
			return
		}
		out.Pull = pull
	}
	s.dc.ReplyOK(req, out)
}

// pullDetail はプルリクエストのブランチ・変わったファイル・レビューを読む。
func (s *Service) pullDetail(ctx context.Context, repo ghRepo, number int, token string) (*protocol.PullDetail, error) {
	base := repoPath(repo.owner, repo.name, "/pulls/"+strconv.Itoa(number))
	var pr ghPull
	if _, err := s.fetch(ctx, base, token, &pr); err != nil {
		return nil, err
	}
	out := &protocol.PullDetail{
		Base: pr.Base.Ref, Head: pr.Head.label(pr.Base), Draft: pr.Draft, Merged: pr.Merged,
		RequestedReviewers: []string{},
		Additions:          pr.Additions, Deletions: pr.Deletions, ChangedFiles: pr.ChangedFiles,
		Files: []protocol.PullFile{}, Reviews: []protocol.PullReview{},
	}
	for _, u := range pr.RequestedReviewers {
		if u != nil && u.Login != "" {
			out.RequestedReviewers = append(out.RequestedReviewers, u.Login)
		}
	}
	q := url.Values{}
	q.Set("per_page", strconv.Itoa(MaxFiles))
	q.Set("page", "1")
	var files []ghPullFile
	hdr, err := s.fetch(ctx, base+"/files?"+q.Encode(), token, &files)
	if err != nil {
		return nil, err
	}
	for _, f := range files {
		out.Files = append(out.Files, protocol.PullFile{
			Path: f.Filename, Status: f.Status, Additions: f.Additions, Deletions: f.Deletions, Patch: f.Patch,
		})
	}
	out.FilesTruncated = hasNext(hdr.Get("Link")) || pr.ChangedFiles > len(out.Files)

	q.Set("per_page", strconv.Itoa(MaxReviews))
	var reviews []ghReview
	if _, err := s.fetch(ctx, base+"/reviews?"+q.Encode(), token, &reviews); err != nil {
		return nil, err
	}
	for _, r := range reviews {
		rv, ok := r.review()
		// 行へのコメントだけの COMMENTED（本文が空）と、書きかけ（PENDING）は出さない
		if !ok || (rv.State == protocol.PullReviewStateCommented && strings.TrimSpace(rv.Body) == "") {
			continue
		}
		out.Reviews = append(out.Reviews, rv)
	}
	return out, nil
}

// ---------- 書き込み ----------

// writeToken は書き込みに使うトークン。無ければ INVALID_PARAM。
func (s *Service) writeToken(ctx context.Context) (string, error) {
	token := s.token(ctx)
	if token == "" {
		return "", &apiError{protocol.ErrorCodeInvalidParam, "GitHub に書き込むには、ホストで gh auth login が必要です"}
	}
	return token, nil
}

// checkText は本文の長さと、空を許すかを確かめる。
func checkText(name, v string, allowEmpty bool, maxRunes int) error {
	if !allowEmpty && strings.TrimSpace(v) == "" {
		return &apiError{protocol.ErrorCodeInvalidParam, name + " が空です"}
	}
	if utf8.RuneCountInString(v) > maxRunes {
		return &apiError{protocol.ErrorCodeInvalidParam, name + " が長すぎます"}
	}
	if !utf8.ValidString(v) {
		return &apiError{protocol.ErrorCodeInvalidParam, name + " が不正です"}
	}
	return nil
}

// writeTarget は書き込みの共通の確認（リポジトリ・番号・トークン）。needNumber でなければ番号は見ない。
func (s *Service) writeTarget(ctx context.Context, repoID string, number int, needNumber bool) (ghRepo, string, error) {
	if needNumber && number < 1 {
		return ghRepo{}, "", &apiError{protocol.ErrorCodeInvalidParam, "number が不正です"}
	}
	repo, err := s.repoOf(ctx, repoID)
	if err != nil {
		return ghRepo{}, "", err
	}
	token, err := s.writeToken(ctx)
	if err != nil {
		return ghRepo{}, "", err
	}
	return repo, token, nil
}

func (s *Service) create(ctx context.Context, req protocol.Envelope) {
	var p protocol.IssueCreate
	if !s.dc.Decode(req, &p) {
		return
	}
	title := strings.TrimSpace(p.Title)
	if err := checkText("title", title, false, MaxTitleRunes); err != nil {
		s.replyErr(req, err)
		return
	}
	if err := checkText("body", p.Body, true, MaxBodyRunes); err != nil {
		s.replyErr(req, err)
		return
	}
	repo, token, err := s.writeTarget(ctx, p.RepoID, 0, false)
	if err != nil {
		s.replyErr(req, err)
		return
	}
	var it ghIssue
	in := map[string]string{"title": title, "body": p.Body}
	if err := s.send(ctx, http.MethodPost, repoPath(repo.owner, repo.name, "/issues"), token, in, &it); err != nil {
		s.replyErr(req, err)
		return
	}
	s.dc.ReplyOK(req, protocol.IssueCreateResponse{Issue: it.summary(repo.repoID)})
}

func (s *Service) comment(ctx context.Context, req protocol.Envelope) {
	var p protocol.IssueCommentCreate
	if !s.dc.Decode(req, &p) {
		return
	}
	if err := checkText("body", p.Body, false, MaxBodyRunes); err != nil {
		s.replyErr(req, err)
		return
	}
	repo, token, err := s.writeTarget(ctx, p.RepoID, p.Number, true)
	if err != nil {
		s.replyErr(req, err)
		return
	}
	var c ghComment
	path := repoPath(repo.owner, repo.name, "/issues/"+strconv.Itoa(p.Number)+"/comments")
	if err := s.send(ctx, http.MethodPost, path, token, map[string]string{"body": p.Body}, &c); err != nil {
		s.replyErr(req, err)
		return
	}
	s.dc.ReplyOK(req, protocol.IssueCommentResponse{
		Comment: protocol.IssueComment{Author: c.User.login(), Body: c.Body, CreatedAt: c.CreatedAt},
	})
}

func (s *Service) assignable(ctx context.Context, req protocol.Envelope) {
	var p protocol.IssueAssignable
	if !s.dc.Decode(req, &p) {
		return
	}
	repo, err := s.repoOf(ctx, p.RepoID)
	if err != nil {
		s.replyErr(req, err)
		return
	}
	q := url.Values{}
	q.Set("per_page", strconv.Itoa(MaxAssignable))
	q.Set("page", "1")
	var users []*ghUser
	if _, err := s.fetch(ctx, repoPath(repo.owner, repo.name, "/assignees?"+q.Encode()), s.token(ctx), &users); err != nil {
		s.replyErr(req, err)
		return
	}
	out := protocol.IssueAssignableResponse{Logins: []string{}}
	for _, u := range users {
		if u != nil && u.Login != "" {
			out.Logins = append(out.Logins, u.Login)
		}
	}
	s.dc.ReplyOK(req, out)
}

func (s *Service) setAssignees(ctx context.Context, req protocol.Envelope) {
	var p protocol.IssueSetAssignees
	if !s.dc.Decode(req, &p) {
		return
	}
	if len(p.Assignees) > maxAssignees {
		s.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "担当者は 10 人までです", nil)
		return
	}
	logins := make([]string, 0, len(p.Assignees))
	for _, a := range p.Assignees {
		if !validLogin(a) {
			s.dc.ReplyError(req, protocol.ErrorCodeInvalidParam, "assignees が不正です", nil)
			return
		}
		logins = append(logins, a)
	}
	repo, token, err := s.writeTarget(ctx, p.RepoID, p.Number, true)
	if err != nil {
		s.replyErr(req, err)
		return
	}
	var it ghIssue
	path := repoPath(repo.owner, repo.name, "/issues/"+strconv.Itoa(p.Number))
	if err := s.send(ctx, http.MethodPatch, path, token, map[string][]string{"assignees": logins}, &it); err != nil {
		s.replyErr(req, err)
		return
	}
	s.dc.ReplyOK(req, protocol.IssueSetAssigneesResponse{Assignees: it.summary(repo.repoID).Assignees})
}

// validLogin は GitHub のログイン名として使える文字だけか（英数字とハイフン、39 文字まで）。
func validLogin(s string) bool {
	if s == "" || len(s) > 39 {
		return false
	}
	for _, r := range s {
		if !(r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9' || r == '-') {
			return false
		}
	}
	return true
}

func repoPath(owner, name, rest string) string {
	return "/repos/" + url.PathEscape(owner) + "/" + url.PathEscape(name) + rest
}

// fetch は GET で GitHub の API を呼んで dst に読む。トークンが拒まれたら（401）認証なしで 1 回だけ呼び直す
// （public のリポジトリは古いトークンでも読めるように）。
func (s *Service) fetch(ctx context.Context, path, token string, dst any) (http.Header, error) {
	hdr, status, body, err := s.do(ctx, http.MethodGet, path, token, nil)
	if err == nil && status == http.StatusUnauthorized && token != "" {
		hdr, status, body, err = s.do(ctx, http.MethodGet, path, "", nil)
	}
	if err != nil {
		return nil, err
	}
	if err := statusError(status, hdr); err != nil {
		return nil, err
	}
	return hdr, decodeBody(body, dst)
}

// send は書き込み（POST・PATCH）で GitHub の API を呼んで dst に読む。認証なしでは呼び直さない。
func (s *Service) send(ctx context.Context, method, path, token string, in, dst any) error {
	payload, err := json.Marshal(in)
	if err != nil {
		return &apiError{protocol.ErrorCodeInternal, "GitHub への要求を作れませんでした"}
	}
	hdr, status, body, err := s.do(ctx, method, path, token, payload)
	if err != nil {
		return err
	}
	if err := writeStatusError(status, hdr); err != nil {
		return err
	}
	return decodeBody(body, dst)
}

func decodeBody(body []byte, dst any) error {
	if err := json.Unmarshal(body, dst, json.RejectUnknownMembers(false)); err != nil {
		return &apiError{protocol.ErrorCodeInternal, "GitHub の応答を解釈できませんでした"}
	}
	return nil
}

func (s *Service) do(ctx context.Context, method, path, token string, payload []byte) (http.Header, int, []byte, error) {
	ctx, cancel := context.WithTimeout(ctx, RequestTimeout)
	defer cancel()
	var rd io.Reader
	if payload != nil {
		rd = bytes.NewReader(payload)
	}
	req, err := http.NewRequestWithContext(ctx, method, strings.TrimRight(s.BaseURL, "/")+path, rd)
	if err != nil {
		return nil, 0, nil, &apiError{protocol.ErrorCodeInternal, "GitHub への要求を作れませんでした"}
	}
	req.Header.Set("Accept", "application/vnd.github+json")
	req.Header.Set("X-GitHub-Api-Version", "2022-11-28")
	req.Header.Set("User-Agent", "remoru")
	if payload != nil {
		req.Header.Set("Content-Type", "application/json")
	}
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
	case status == http.StatusUnprocessableEntity:
		return &apiError{protocol.ErrorCodeInvalidParam, "GitHub が検索の条件を受け付けませんでした（private のリポジトリや自分のアサインには、ホストで gh auth login が必要です）"}
	case status == http.StatusUnauthorized || status == http.StatusForbidden:
		return &apiError{protocol.ErrorCodeInternal, fmt.Sprintf("GitHub に拒否されました（HTTP %d）", status)}
	default:
		return &apiError{protocol.ErrorCodeInternal, fmt.Sprintf("GitHub から Issue を読めませんでした（HTTP %d）", status)}
	}
}

// writeStatusError は書き込みの失敗（404 は権限が無いときも返る）。
func writeStatusError(status int, hdr http.Header) error {
	switch {
	case status >= 200 && status < 300:
		return nil
	case status == http.StatusNotFound:
		return &apiError{protocol.ErrorCodeNotFound, "GitHub で見つからないか、書き込む権限がありません"}
	case status == http.StatusGone:
		return &apiError{protocol.ErrorCodeNotFound, "このリポジトリは Issue が無効です"}
	case status == http.StatusTooManyRequests || (status == http.StatusForbidden && hdr.Get("X-RateLimit-Remaining") == "0"):
		return &apiError{protocol.ErrorCodeInternal, "GitHub の API の利用上限に達しました。しばらく待ってください"}
	case status == http.StatusUnprocessableEntity:
		return &apiError{protocol.ErrorCodeInvalidParam, "GitHub が受け付けませんでした（担当にできない人がいる、など）"}
	case status == http.StatusUnauthorized:
		return &apiError{protocol.ErrorCodeInvalidParam, "GitHub のトークンが無効です。ホストで gh auth login し直してください"}
	case status == http.StatusForbidden:
		return &apiError{protocol.ErrorCodeNotFound, "GitHub に書き込む権限がありません（HTTP 403）"}
	default:
		return &apiError{protocol.ErrorCodeInternal, fmt.Sprintf("GitHub に書き込めませんでした（HTTP %d）", status)}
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
	// 検索の結果にだけ付く
	RepositoryURL string    `json:"repository_url"`
	Assignees     []*ghUser `json:"assignees"`
	Labels        []struct {
		Name  string `json:"name"`
		Color string `json:"color"`
	} `json:"labels"`
	PullRequest *struct{} `json:"pull_request"`
}

func (it ghIssue) summary(repoID string) protocol.IssueSummary {
	state := protocol.IssueStateOpen
	if it.State == string(protocol.IssueStateClosed) {
		state = protocol.IssueStateClosed
	}
	labels := make([]protocol.IssueLabel, 0, len(it.Labels))
	for _, l := range it.Labels {
		labels = append(labels, protocol.IssueLabel{Name: l.Name, Color: validColor(l.Color)})
	}
	assignees := make([]string, 0, len(it.Assignees))
	for _, a := range it.Assignees {
		if a != nil && a.Login != "" {
			assignees = append(assignees, a.Login)
		}
	}
	kind := protocol.IssueKindIssue
	if it.PullRequest != nil {
		kind = protocol.IssueKindPull
	}
	return protocol.IssueSummary{
		RepoID: repoID, Kind: kind, Assignees: assignees,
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

type ghBranch struct {
	Ref  string `json:"ref"`
	Repo *struct {
		FullName string `json:"full_name"`
	} `json:"repo"`
	User *ghUser `json:"user"`
}

// label は取り込み元のブランチ名。fork なら "owner:branch"。
func (b ghBranch) label(base ghBranch) string {
	if b.Repo != nil && base.Repo != nil && !strings.EqualFold(b.Repo.FullName, base.Repo.FullName) && b.User != nil {
		return b.User.Login + ":" + b.Ref
	}
	return b.Ref
}

type ghPull struct {
	Base               ghBranch  `json:"base"`
	Head               ghBranch  `json:"head"`
	Draft              bool      `json:"draft"`
	Merged             bool      `json:"merged"`
	RequestedReviewers []*ghUser `json:"requested_reviewers"`
	Additions          int       `json:"additions"`
	Deletions          int       `json:"deletions"`
	ChangedFiles       int       `json:"changed_files"`
}

type ghPullFile struct {
	Filename  string `json:"filename"`
	Status    string `json:"status"`
	Additions int    `json:"additions"`
	Deletions int    `json:"deletions"`
	Patch     string `json:"patch"`
}

type ghReview struct {
	User        *ghUser `json:"user"`
	State       string  `json:"state"`
	Body        string  `json:"body"`
	SubmittedAt string  `json:"submitted_at"`
}

// review は protocol の形にする。PENDING（書きかけ）など知らない状態は ok = false。
func (r ghReview) review() (protocol.PullReview, bool) {
	states := map[string]protocol.PullReviewState{
		"APPROVED":          protocol.PullReviewStateApproved,
		"CHANGES_REQUESTED": protocol.PullReviewStateChangesRequested,
		"COMMENTED":         protocol.PullReviewStateCommented,
		"DISMISSED":         protocol.PullReviewStateDismissed,
	}
	st, ok := states[r.State]
	if !ok {
		st = protocol.PullReviewStateCommented
	}
	return protocol.PullReview{Author: r.User.login(), State: st, Body: r.Body, SubmittedAt: r.SubmittedAt}, ok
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
