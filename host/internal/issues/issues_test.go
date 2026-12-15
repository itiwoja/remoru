package issues

import (
	"context"
	"encoding/json/v2"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/itiwoja/remoru/host/internal/dispatch/dispatchtest"
	"github.com/itiwoja/remoru/host/internal/id"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/internal/protocol"
)

func TestParseGitHubRemote(t *testing.T) {
	ok := map[string][2]string{
		"https://github.com/itiwoja/remoru":     {"itiwoja", "remoru"},
		"https://github.com/itiwoja/remoru.git": {"itiwoja", "remoru"},
		"https://github.com/itiwoja/remoru/":    {"itiwoja", "remoru"},
		"https://user@GitHub.com/o/r.js.git":    {"o", "r.js"},
		"ssh://git@github.com/o/r.git":          {"o", "r"},
		"ssh://git@github.com:22/o/r":           {"o", "r"},
		"git@github.com:o/my-repo.git":          {"o", "my-repo"},
		"  git@github.com:o/r  ":                {"o", "r"},
	}
	for in, want := range ok {
		o, n, got := ParseGitHubRemote(in)
		if !got || o != want[0] || n != want[1] {
			t.Errorf("%q → %q %q %v, want %v", in, o, n, got, want)
		}
	}
	for _, in := range []string{
		"https://gitlab.com/o/r", "http://github.com/o/r", "git://github.com/o/r", "https://github.com/o",
		"https://github.com/o/r/issues", "git@gitlab.com:o/r", "/local/path", "https://github.com/../r",
		"https://github.com.evil.example/o/r", "github.com:o/r",
	} {
		if _, _, got := ParseGitHubRemote(in); got {
			t.Errorf("%q should be rejected", in)
		}
	}
}

func TestHasNext(t *testing.T) {
	if !hasNext(`<https://api.github.com/x?page=2>; rel="next", <https://api.github.com/x?page=5>; rel="last"`) {
		t.Fatal("next not found")
	}
	if hasNext(`<https://api.github.com/x?page=1>; rel="prev"`) || hasNext("") {
		t.Fatal("unexpected next")
	}
}

type fixture struct {
	t   *testing.T
	s   *Service
	rec *dispatchtest.Recorder

	mu       sync.Mutex
	requests []*http.Request
}

func newFixture(t *testing.T, handler http.HandlerFunc) *fixture {
	dc, rec := dispatchtest.Setup(t)
	f := &fixture{t: t, rec: rec}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		f.mu.Lock()
		f.requests = append(f.requests, r)
		f.mu.Unlock()
		handler(w, r)
	}))
	t.Cleanup(srv.Close)
	f.s = New(dc)
	f.s.BaseURL = srv.URL
	f.s.Client = srv.Client()
	f.s.Token = func(context.Context) string { return "" }
	return f
}

func (f *fixture) addRepo(remote string, state protocol.RepoStatus) string {
	f.t.Helper()
	rid := id.New()
	err := f.s.dc.Store.PutRepo(context.Background(), store.Repo{
		ID: rid, Name: "r", RemoteURL: remote, Path: "/repos/" + rid,
		DefaultHarness: protocol.HarnessKindPi, CloneState: state, CreatedAt: time.Now().UnixMilli(),
	})
	if err != nil {
		f.t.Fatal(err)
	}
	return rid
}

func (f *fixture) do(typ string, data any) protocol.Envelope {
	f.t.Helper()
	req := dispatchtest.Req(typ, data)
	f.s.Handle(context.Background(), req)
	r, ok := f.rec.Reply(req.ID)
	if !ok {
		f.t.Fatalf("no reply to %s", typ)
	}
	return r
}

func expectErr(t *testing.T, env protocol.Envelope, code protocol.ErrorCode) {
	t.Helper()
	if env.Error == nil || env.Error.Code != code {
		t.Fatalf("expected %s, got %+v data=%s", code, env.Error, env.Data)
	}
}

func decode[T any](t *testing.T, env protocol.Envelope) T {
	t.Helper()
	if env.Error != nil {
		t.Fatalf("unexpected error: %+v", env.Error)
	}
	var v T
	if err := json.Unmarshal(env.Data, &v); err != nil {
		t.Fatal(err)
	}
	return v
}

const searchJSON = `{"total_count": 41, "incomplete_results": false, "items": [
 {"number": 3, "title": "落ちる", "state": "open", "user": {"login": "octo"}, "comments": 2,
  "repository_url": "https://api.github.com/repos/O/R",
  "assignees": [{"login": "octo"}, null, {"login": "hubot"}],
  "created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-03T00:00:00Z", "html_url": "https://github.com/o/r/issues/3",
  "labels": [{"name": "bug", "color": "D73A4A"}, {"name": "x", "color": "url(evil)"}], "body": "本文"},
 {"number": 2, "title": "PR", "state": "open", "user": {"login": "octo"}, "comments": 0,
  "repository_url": "https://api.github.com/repos/o/r",
  "created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-02T00:00:00Z", "html_url": "https://github.com/o/r/pull/2",
  "labels": [], "pull_request": {"url": "x"}},
 {"number": 9, "title": "他の", "state": "open", "user": null, "comments": 0,
  "repository_url": "https://api.github.com/repos/a/b",
  "created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T00:00:00Z", "html_url": "https://github.com/a/b/issues/9", "labels": []},
 {"number": 1, "title": "知らない", "state": "open", "user": null, "comments": 0,
  "repository_url": "https://api.github.com/repos/x/y",
  "created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T00:00:00Z", "html_url": "https://github.com/x/y/issues/1", "labels": []}
]}`

func TestList(t *testing.T) {
	f := newFixture(t, func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/search/issues" {
			http.NotFound(w, r)
			return
		}
		w.Header().Set("Link", `<x?page=2>; rel="next"`)
		w.Write([]byte(searchJSON))
	})
	f.s.Token = func(context.Context) string { return "tok" }
	r1 := f.addRepo("git@github.com:o/r.git", protocol.RepoStatusReady)
	r2 := f.addRepo("https://github.com/a/b", protocol.RepoStatusReady)
	f.addRepo("https://github.com/O/R", protocol.RepoStatusReady) // 同じ GitHub のリポジトリ：先のほうにまとめる
	f.addRepo("https://gitlab.com/g/l", protocol.RepoStatusReady) // GitHub でないので「すべて」に入れない
	f.addRepo("https://github.com/c/d", protocol.RepoStatusCloning)

	res := decode[protocol.IssueListResponse](t, f.do("issue.list", protocol.IssueList{State: protocol.IssueStateOpen, AssignedToMe: true, Page: 2}))
	if !res.HasMore || res.TotalCount != 41 || len(res.Issues) != 2 {
		t.Fatalf("got %+v", res)
	}
	a := res.Issues[0]
	if a.RepoID != r1 || a.Number != 3 || a.Author != "octo" || a.Comments != 2 || len(a.Labels) != 2 ||
		a.Labels[0].Color != "d73a4a" || a.Labels[1].Color != "" || strings.Join(a.Assignees, ",") != "octo,hubot" {
		t.Fatalf("issue = %+v", a)
	}
	if b := res.Issues[1]; b.RepoID != r2 || b.Author != "ghost" || b.Assignees == nil {
		t.Fatalf("issue = %+v", b)
	}
	q := f.requests[0].URL.Query()
	if q.Get("q") != "is:issue state:open assignee:@me repo:o/r repo:a/b" || q.Get("page") != "2" ||
		q.Get("per_page") != "30" || q.Get("sort") != "updated" || q.Get("order") != "desc" {
		t.Fatalf("query = %v", q)
	}
	if f.requests[0].Header.Get("Authorization") != "Bearer tok" {
		t.Fatal("token not sent")
	}

	if a.Kind != protocol.IssueKindIssue {
		t.Fatalf("kind = %q", a.Kind)
	}

	// リポジトリを指定する
	decode[protocol.IssueListResponse](t, f.do("issue.list", protocol.IssueList{RepoIDs: []string{r2}, State: protocol.IssueStateClosed, Page: 1}))
	if q := f.requests[1].URL.Query().Get("q"); q != "is:issue state:closed repo:a/b" {
		t.Fatalf("q = %q", q)
	}

	// プルリクエスト：Issue は出さない
	res = decode[protocol.IssueListResponse](t, f.do("issue.list", protocol.IssueList{RepoIDs: []string{r1}, Kind: protocol.IssueKindPull, State: protocol.IssueStateOpen, Page: 1}))
	if q := f.requests[2].URL.Query().Get("q"); q != "is:pull state:open repo:o/r" {
		t.Fatalf("q = %q", q)
	}
	if len(res.Issues) != 1 || res.Issues[0].Number != 2 || res.Issues[0].Kind != protocol.IssueKindPull {
		t.Fatalf("pulls = %+v", res.Issues)
	}
	expectErr(t, f.do("issue.list", protocol.IssueList{Kind: "commit", State: protocol.IssueStateOpen, Page: 1}), protocol.ErrorCodeInvalidParam)
}

func TestListParams(t *testing.T) {
	f := newFixture(t, func(w http.ResponseWriter, r *http.Request) { w.Write([]byte(`{"total_count": 0, "items": []}`)) })
	// GitHub のリポジトリが無い
	f.addRepo("https://gitlab.com/o/r", protocol.RepoStatusReady)
	expectErr(t, f.do("issue.list", protocol.IssueList{State: "open", Page: 1}), protocol.ErrorCodeInvalidParam)

	gh := f.addRepo("https://github.com/o/r", protocol.RepoStatusReady)
	expectErr(t, f.do("issue.list", protocol.IssueList{RepoIDs: []string{gh}, State: "all", Page: 1}), protocol.ErrorCodeInvalidParam)
	expectErr(t, f.do("issue.list", protocol.IssueList{RepoIDs: []string{gh}, State: "open", Page: 0}), protocol.ErrorCodeInvalidParam)
	expectErr(t, f.do("issue.list", protocol.IssueList{RepoIDs: []string{gh}, State: "open", Page: 35}), protocol.ErrorCodeInvalidParam)
	expectErr(t, f.do("issue.list", protocol.IssueList{RepoIDs: []string{"../x"}, State: "open", Page: 1}), protocol.ErrorCodeInvalidParam)
	expectErr(t, f.do("issue.list", protocol.IssueList{RepoIDs: []string{id.New()}, State: "open", Page: 1}), protocol.ErrorCodeNotFound)
	cloning := f.addRepo("https://github.com/o/r", protocol.RepoStatusCloning)
	expectErr(t, f.do("issue.list", protocol.IssueList{RepoIDs: []string{cloning}, State: "open", Page: 1}), protocol.ErrorCodeNotFound)
	gl := f.addRepo("https://gitlab.com/o/r", protocol.RepoStatusReady)
	expectErr(t, f.do("issue.list", protocol.IssueList{RepoIDs: []string{gh, gl}, State: "open", Page: 1}), protocol.ErrorCodeInvalidParam)
	// トークンが無いのに自分のアサイン
	env := f.do("issue.list", protocol.IssueList{RepoIDs: []string{gh}, State: "open", AssignedToMe: true, Page: 1})
	expectErr(t, env, protocol.ErrorCodeInvalidParam)
	if !strings.Contains(env.Error.Message, "gh auth login") {
		t.Fatalf("message = %q", env.Error.Message)
	}
	if len(f.requests) != 0 {
		t.Fatalf("GitHub was called %d times", len(f.requests))
	}
	res := decode[protocol.IssueListResponse](t, f.do("issue.list", protocol.IssueList{RepoIDs: []string{gh}, State: "closed", Page: 1}))
	if res.Issues == nil || len(res.Issues) != 0 || res.HasMore {
		t.Fatalf("got %+v", res)
	}
}

func TestGet(t *testing.T) {
	f := newFixture(t, func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/repos/o/r/issues/3":
			w.Write([]byte(`{"number": 3, "title": "落ちる", "state": "closed", "user": {"login": "octo"}, "comments": 2,
			  "created_at": "a", "updated_at": "b", "html_url": "https://github.com/o/r/issues/3", "labels": [], "body": "# 手順"}`))
		case "/repos/o/r/issues/3/comments":
			w.Write([]byte(`[{"user": {"login": "a"}, "body": "c1", "created_at": "t1"}, {"user": null, "body": "c2", "created_at": "t2"}]`))
		case "/repos/o/r/issues/2":
			w.Write([]byte(`{"number": 2, "title": "PR", "state": "open", "user": null, "comments": 0, "labels": [], "pull_request": {}}`))
		case "/repos/o/r/pulls/2":
			w.Write([]byte(`{"base": {"ref": "main", "repo": {"full_name": "o/r"}}, "head": {"ref": "fix", "repo": {"full_name": "fk/r"}, "user": {"login": "fk"}},
			  "draft": true, "merged": false, "requested_reviewers": [{"login": "hubot"}, null], "additions": 5, "deletions": 2, "changed_files": 2}`))
		case "/repos/o/r/pulls/2/files":
			w.Write([]byte(`[{"filename": "a.go", "status": "modified", "additions": 5, "deletions": 2, "patch": "@@ -1 +1 @@\n-a\n+b"},
			  {"filename": "img.png", "status": "added", "additions": 0, "deletions": 0}]`))
		case "/repos/o/r/pulls/2/reviews":
			w.Write([]byte(`[{"user": {"login": "hubot"}, "state": "APPROVED", "body": "", "submitted_at": "t1"},
			  {"user": {"login": "a"}, "state": "COMMENTED", "body": "", "submitted_at": "t2"},
			  {"user": {"login": "a"}, "state": "PENDING", "body": "書きかけ"},
			  {"user": null, "state": "CHANGES_REQUESTED", "body": "直して", "submitted_at": "t3"}]`))
		default:
			http.NotFound(w, r)
		}
	})
	rid := f.addRepo("https://github.com/o/r.git", protocol.RepoStatusReady)
	res := decode[protocol.IssueGetResponse](t, f.do("issue.get", protocol.IssueGet{RepoID: rid, Number: 3}))
	if res.Issue.RepoID != rid || res.Issue.Body != "# 手順" || res.Issue.State != protocol.IssueStateClosed || len(res.Comments) != 2 ||
		res.Comments[1].Author != "ghost" || res.Comments[0].Body != "c1" || res.CommentsTruncated {
		t.Fatalf("got %+v", res)
	}
	if res.Pull != nil || res.Issue.Kind != protocol.IssueKindIssue {
		t.Fatalf("pull = %+v", res.Pull)
	}
	// プルリクエストはブランチ・ファイル・レビューを足す
	pr := decode[protocol.IssueGetResponse](t, f.do("issue.get", protocol.IssueGet{RepoID: rid, Number: 2}))
	p := pr.Pull
	if pr.Issue.Kind != protocol.IssueKindPull || p == nil || p.Base != "main" || p.Head != "fk:fix" || !p.Draft ||
		strings.Join(p.RequestedReviewers, ",") != "hubot" || p.ChangedFiles != 2 || len(p.Files) != 2 ||
		p.Files[0].Patch != "@@ -1 +1 @@\n-a\n+b" || p.Files[1].Patch != "" || p.FilesTruncated {
		t.Fatalf("pull = %+v", p)
	}
	if len(p.Reviews) != 2 || p.Reviews[0].State != protocol.PullReviewStateApproved ||
		p.Reviews[1].State != protocol.PullReviewStateChangesRequested || p.Reviews[1].Author != "ghost" {
		t.Fatalf("reviews = %+v", p.Reviews)
	}
	expectErr(t, f.do("issue.get", protocol.IssueGet{RepoID: rid, Number: 9}), protocol.ErrorCodeNotFound)
	expectErr(t, f.do("issue.get", protocol.IssueGet{RepoID: rid, Number: 0}), protocol.ErrorCodeInvalidParam)
}

func TestTokenAndErrors(t *testing.T) {
	const secret = "ghp_secret_token"
	status := http.StatusOK
	f := newFixture(t, func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Authorization") == "Bearer "+secret {
			// 古いトークン：拒否する
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		if status == http.StatusForbidden {
			w.Header().Set("X-RateLimit-Remaining", "0")
		}
		w.WriteHeader(status)
		w.Write([]byte(`{"total_count": 0, "items": []}`))
	})
	f.s.Token = func(context.Context) string { return secret }
	rid := f.addRepo("https://github.com/o/r", protocol.RepoStatusReady)
	// 401 なら認証なしで呼び直す
	decode[protocol.IssueListResponse](t, f.do("issue.list", protocol.IssueList{RepoIDs: []string{rid}, State: "open", Page: 1}))
	if len(f.requests) != 2 || f.requests[1].Header.Get("Authorization") != "" {
		t.Fatalf("requests = %d", len(f.requests))
	}
	for _, c := range []struct {
		status int
		code   protocol.ErrorCode
		want   string
	}{
		{http.StatusForbidden, protocol.ErrorCodeInternal, "利用上限"},
		{http.StatusNotFound, protocol.ErrorCodeNotFound, "見つかりません"},
		{http.StatusGone, protocol.ErrorCodeNotFound, "無効"},
		{http.StatusUnprocessableEntity, protocol.ErrorCodeInvalidParam, "gh auth login"},
		{http.StatusBadGateway, protocol.ErrorCodeInternal, "HTTP 502"},
	} {
		status = c.status
		env := f.do("issue.list", protocol.IssueList{RepoIDs: []string{rid}, State: "open", Page: 1})
		expectErr(t, env, c.code)
		if !strings.Contains(env.Error.Message, c.want) || strings.Contains(env.Error.Message, secret) {
			t.Fatalf("%d: message = %q", c.status, env.Error.Message)
		}
	}
}

// writeServer は書き込みの API を真似る。受け取った本文を bodies に残す。
func writeServer(bodies map[string]map[string]any, status *int) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		key := r.Method + " " + r.URL.Path
		if r.Method != http.MethodGet {
			var in map[string]any
			if err := json.UnmarshalRead(r.Body, &in); err != nil || r.Header.Get("Content-Type") != "application/json" {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			bodies[key] = in
		}
		if *status != http.StatusOK {
			w.WriteHeader(*status)
			return
		}
		switch key {
		case "POST /repos/o/r/issues":
			w.WriteHeader(http.StatusCreated)
			w.Write([]byte(`{"number": 7, "title": "新しい", "state": "open", "user": {"login": "me"}, "comments": 0,
			  "created_at": "t", "updated_at": "t", "html_url": "https://github.com/o/r/issues/7", "labels": [], "body": "b"}`))
		case "POST /repos/o/r/issues/3/comments":
			w.WriteHeader(http.StatusCreated)
			w.Write([]byte(`{"user": {"login": "me"}, "body": "ありがとう", "created_at": "t"}`))
		case "GET /repos/o/r/assignees":
			w.Write([]byte(`[{"login": "me"}, {"login": "octo"}, null]`))
		case "PATCH /repos/o/r/issues/3":
			w.Write([]byte(`{"number": 3, "title": "x", "state": "open", "user": null, "assignees": [{"login": "octo"}], "labels": []}`))
		default:
			http.NotFound(w, r)
		}
	}
}

func TestWrite(t *testing.T) {
	bodies := map[string]map[string]any{}
	status := http.StatusOK
	f := newFixture(t, writeServer(bodies, &status))
	rid := f.addRepo("https://github.com/o/r", protocol.RepoStatusReady)

	// トークンが無ければ GitHub を呼ばずに断る
	env := f.do("issue.create", protocol.IssueCreate{RepoID: rid, Title: "t"})
	expectErr(t, env, protocol.ErrorCodeInvalidParam)
	if !strings.Contains(env.Error.Message, "gh auth login") || len(f.requests) != 0 {
		t.Fatalf("message = %q, requests = %d", env.Error.Message, len(f.requests))
	}
	f.s.Token = func(context.Context) string { return "tok" }

	c := decode[protocol.IssueCreateResponse](t, f.do("issue.create", protocol.IssueCreate{RepoID: rid, Title: "  新しい  ", Body: "b"}))
	if c.Issue.Number != 7 || c.Issue.RepoID != rid || c.Issue.Kind != protocol.IssueKindIssue {
		t.Fatalf("created = %+v", c.Issue)
	}
	if in := bodies["POST /repos/o/r/issues"]; in["title"] != "新しい" || in["body"] != "b" {
		t.Fatalf("body = %v", in)
	}
	if f.requests[0].Header.Get("Authorization") != "Bearer tok" {
		t.Fatal("token not sent")
	}

	cm := decode[protocol.IssueCommentResponse](t, f.do("issue.comment", protocol.IssueCommentCreate{RepoID: rid, Number: 3, Body: "ありがとう"}))
	if cm.Comment.Author != "me" || cm.Comment.Body != "ありがとう" || bodies["POST /repos/o/r/issues/3/comments"]["body"] != "ありがとう" {
		t.Fatalf("comment = %+v", cm)
	}

	as := decode[protocol.IssueAssignableResponse](t, f.do("issue.assignable", protocol.IssueAssignable{RepoID: rid}))
	if strings.Join(as.Logins, ",") != "me,octo" {
		t.Fatalf("assignable = %+v", as)
	}

	sa := decode[protocol.IssueSetAssigneesResponse](t, f.do("issue.setAssignees", protocol.IssueSetAssignees{RepoID: rid, Number: 3, Assignees: []string{"octo"}}))
	if strings.Join(sa.Assignees, ",") != "octo" {
		t.Fatalf("assignees = %+v", sa)
	}
	if got := bodies["PATCH /repos/o/r/issues/3"]["assignees"]; len(got.([]any)) != 1 {
		t.Fatalf("body = %v", got)
	}
	// 空で全員外す（null ではなく [] を送る）
	f.do("issue.setAssignees", protocol.IssueSetAssignees{RepoID: rid, Number: 3})
	if got, ok := bodies["PATCH /repos/o/r/issues/3"]["assignees"].([]any); !ok || len(got) != 0 {
		t.Fatalf("body = %v", bodies["PATCH /repos/o/r/issues/3"])
	}
}

func TestWriteParams(t *testing.T) {
	bodies := map[string]map[string]any{}
	status := http.StatusOK
	f := newFixture(t, writeServer(bodies, &status))
	f.s.Token = func(context.Context) string { return "tok" }
	rid := f.addRepo("https://github.com/o/r", protocol.RepoStatusReady)
	gl := f.addRepo("https://gitlab.com/o/r", protocol.RepoStatusReady)
	long := strings.Repeat("あ", MaxBodyRunes+1)
	for _, c := range []struct {
		typ  string
		data any
		code protocol.ErrorCode
	}{
		{"issue.create", protocol.IssueCreate{RepoID: rid, Title: "  "}, protocol.ErrorCodeInvalidParam},
		{"issue.create", protocol.IssueCreate{RepoID: rid, Title: strings.Repeat("a", MaxTitleRunes+1)}, protocol.ErrorCodeInvalidParam},
		{"issue.create", protocol.IssueCreate{RepoID: rid, Title: "t", Body: long}, protocol.ErrorCodeInvalidParam},
		{"issue.create", protocol.IssueCreate{RepoID: gl, Title: "t"}, protocol.ErrorCodeInvalidParam},
		{"issue.create", protocol.IssueCreate{RepoID: id.New(), Title: "t"}, protocol.ErrorCodeNotFound},
		{"issue.comment", protocol.IssueCommentCreate{RepoID: rid, Number: 3, Body: " \n"}, protocol.ErrorCodeInvalidParam},
		{"issue.comment", protocol.IssueCommentCreate{RepoID: rid, Number: 0, Body: "b"}, protocol.ErrorCodeInvalidParam},
		{"issue.setAssignees", protocol.IssueSetAssignees{RepoID: rid, Number: 3, Assignees: []string{"a b"}}, protocol.ErrorCodeInvalidParam},
		{"issue.setAssignees", protocol.IssueSetAssignees{RepoID: rid, Number: 3, Assignees: strings.Split("a,b,c,d,e,f,g,h,i,j,k", ",")}, protocol.ErrorCodeInvalidParam},
	} {
		expectErr(t, f.do(c.typ, c.data), c.code)
	}
	if len(f.requests) != 0 {
		t.Fatalf("GitHub was called %d times", len(f.requests))
	}
	// GitHub の失敗
	for _, c := range []struct {
		status int
		code   protocol.ErrorCode
		want   string
	}{
		{http.StatusUnprocessableEntity, protocol.ErrorCodeInvalidParam, "受け付けませんでした"},
		{http.StatusNotFound, protocol.ErrorCodeNotFound, "権限"},
		{http.StatusForbidden, protocol.ErrorCodeNotFound, "権限"},
		{http.StatusUnauthorized, protocol.ErrorCodeInvalidParam, "gh auth login"},
		{http.StatusBadGateway, protocol.ErrorCodeInternal, "HTTP 502"},
	} {
		status = c.status
		before := len(f.requests)
		env := f.do("issue.comment", protocol.IssueCommentCreate{RepoID: rid, Number: 3, Body: "b"})
		expectErr(t, env, c.code)
		if !strings.Contains(env.Error.Message, c.want) {
			t.Fatalf("%d: message = %q", c.status, env.Error.Message)
		}
		// 書き込みは認証なしで呼び直さない
		if len(f.requests) != before+1 {
			t.Fatalf("%d: requests = %d", c.status, len(f.requests)-before)
		}
	}
}
