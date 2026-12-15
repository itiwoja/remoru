package protocol

import (
	"encoding/json/v2"
	"reflect"
	"strings"
	"testing"
)

// roundtrip は JSON を型に読み、書き戻した JSON が元と同じ値になることを確かめる。
// Rust 版（remoru-protocol）のテストの JSON をそのまま使い、送受信の形が変わらないことを見る。
func roundtrip[T any](t *testing.T, raw string) T {
	t.Helper()
	var v T
	if err := json.Unmarshal([]byte(raw), &v); err != nil {
		t.Fatalf("unmarshal %T: %v", v, err)
	}
	back, err := json.Marshal(v)
	if err != nil {
		t.Fatalf("marshal %T: %v", v, err)
	}
	assertSameJSON(t, raw, string(back))
	return v
}

func assertSameJSON(t *testing.T, want, got string) {
	t.Helper()
	var w, g any
	if err := json.Unmarshal([]byte(want), &w); err != nil {
		t.Fatalf("want is not JSON: %v", err)
	}
	if err := json.Unmarshal([]byte(got), &g); err != nil {
		t.Fatalf("got is not JSON: %v", err)
	}
	if !reflect.DeepEqual(w, g) {
		t.Fatalf("JSON differs\nwant: %s\n got: %s", want, got)
	}
}

func mustMarshal(t *testing.T, v any) string {
	t.Helper()
	b, err := json.Marshal(v)
	if err != nil {
		t.Fatalf("marshal %T: %v", v, err)
	}
	return string(b)
}

func TestEnvelope(t *testing.T) {
	env := roundtrip[Envelope](t, `{ "v": 1, "id": "c-000042", "type": "chat.send", "ref": null, "seq": null, "data": {}, "error": null }`)
	if env.Type != "chat.send" {
		t.Fatalf("type = %q", env.Type)
	}
	roundtrip[Envelope](t, `{ "v": 1, "id": "h-1", "type": "file.save", "ref": "c-7", "seq": 12, "data": null,
		"error": { "code": "FILE_CONFLICT", "message": "衝突", "details": { "currentRev": "ab", "currentContent": "x" } } }`)
}

func TestEnvelopeZeroValuesAreNull(t *testing.T) {
	// data・details を入れずに送っても null になる（Rust 版の既定と同じ）
	got := mustMarshal(t, Envelope{V: ProtocolVersion, ID: "h-1", Type: "conn.deny",
		Error: &ErrorBody{Code: ErrorCodeAuthFailed, Message: "トークンが違います"}})
	assertSameJSON(t, `{ "v": 1, "id": "h-1", "type": "conn.deny", "ref": null, "seq": null, "data": null,
		"error": { "code": "AUTH_FAILED", "message": "トークンが違います", "details": null } }`, got)
}

func TestErrorDetails(t *testing.T) {
	got := mustMarshal(t, ErrorBody{Code: ErrorCodeSessionExists, Message: "m",
		Details: ErrorDetails(SessionExistsDetails{SessionID: "s-1"})})
	assertSameJSON(t, `{ "code": "SESSION_EXISTS", "message": "m", "details": { "sessionId": "s-1" } }`, got)
	got = mustMarshal(t, ErrorBody{Code: ErrorCodeCloneFailed, Message: "m",
		Details: ErrorDetails(CloneFailedDetails{Reason: "auth"})})
	assertSameJSON(t, `{ "code": "CLONE_FAILED", "message": "m", "details": { "reason": "auth" } }`, got)
}

func TestNames(t *testing.T) {
	if got := mustMarshal(t, HarnessKindPi); got != `"pi"` {
		t.Fatalf("harness = %s", got)
	}
	if got := mustMarshal(t, HarnessKindClaudeCode); got != `"claude-code"` {
		t.Fatalf("harness = %s", got)
	}
	if got := mustMarshal(t, HarnessKindAntigravity); got != `"antigravity"` {
		t.Fatalf("harness = %s", got)
	}
	if got := mustMarshal(t, ErrorCodeSeqTooOld); got != `"SEQ_TOO_OLD"` {
		t.Fatalf("error code = %s", got)
	}
}

func TestParts(t *testing.T) {
	p := roundtrip[Part](t, `{ "kind": "text", "text": "続き" }`)
	if p.Kind != PartKindText || p.Text != "続き" {
		t.Fatalf("text part = %+v", p)
	}
	roundtrip[Part](t, `{ "kind": "text", "text": "" }`)
	roundtrip[Part](t, `{ "kind": "tool", "toolId": "t-1", "name": "read", "summary": "src/main.rs を読んだ", "state": "done" }`)
	roundtrip[Part](t, `{ "kind": "file_edit", "path": "src/main.rs", "added": 3, "removed": 1 }`)
	c := roundtrip[Part](t, `{ "kind": "compaction", "reason": "threshold", "summary": "要約", "tokensBefore": 150000, "tokensAfter": 32000 }`)
	if c.Reason != CompactionThreshold || c.Summary != "要約" || *c.TokensBefore != 150000 || *c.TokensAfter != 32000 {
		t.Fatalf("compaction part = %+v", c)
	}
	roundtrip[Part](t, `{ "kind": "compaction", "reason": "manual", "summary": "", "tokensBefore": null, "tokensAfter": null }`)
}

func TestPartUnknownKind(t *testing.T) {
	var p Part
	if err := json.Unmarshal([]byte(`{ "kind": "image", "url": "x" }`), &p); err == nil {
		t.Fatal("unknown kind must be an error")
	}
	if _, err := json.Marshal(Part{}); err == nil {
		t.Fatal("part without kind must not marshal")
	}
}

func TestConn(t *testing.T) {
	roundtrip[ConnHello](t, `{ "token": "t", "clientVersion": "1.0.0", "clientOs": "web", "userAgent": "Mozilla/5.0" }`)
	roundtrip[ConnHello](t, `{ "token": "t", "clientVersion": "0.1.0", "clientOs": "windows", "userAgent": null }`)
	roundtrip[ConnWelcome](t, `{ "hostVersion": "0.1.0", "currentSeq": 42, "capabilities": ["pi"],
		"activeRuns": [ { "runId": "r-1", "sessionId": "s-1", "kind": "chat" }, { "runId": "r-2", "sessionId": "s-1", "kind": "shell" } ] }`)
	roundtrip[HostStatus](t, `{ "uptimeSec": 3600, "activeRuns": 2, "clients": 1 }`)
	roundtrip[ConnResync](t, `{ "lastSeq": 41 }`)
}

func TestNilSlicesAreEmptyArrays(t *testing.T) {
	// Web は配列を前提に読むので、nil でも [] で出す
	assertSameJSON(t, `{ "hostVersion": "0.1.0", "currentSeq": 0, "capabilities": [], "activeRuns": [] }`,
		mustMarshal(t, ConnWelcome{HostVersion: "0.1.0"}))
	assertSameJSON(t, `{ "messages": [], "oldestSeq": null, "hasMore": false }`, mustMarshal(t, HistLoadResponse{}))
	assertSameJSON(t, `{ "id": "m", "name": "", "efforts": [], "defaultEffort": null }`, mustMarshal(t, AiModel{ID: "m"}))
}

func TestRepo(t *testing.T) {
	roundtrip[RepoListResponse](t, `{ "repos": [ { "repoId": "r-1", "name": "remoru", "defaultBranch": "main", "harness": "pi", "status": "ready" } ] }`)
	roundtrip[RepoAddResponse](t, `{ "repoId": "r-2", "status": "cloning" }`)
	roundtrip[RepoCloneProgress](t, `{ "repoId": "r-2", "phase": "receiving", "receivedBytes": 1024, "message": null }`)
	roundtrip[RepoCloneProgress](t, `{ "repoId": "r-2", "phase": "done", "receivedBytes": 4096, "message": "完了" }`)
	roundtrip[TreeListResponse](t, `{ "worktrees": [ { "branch": "main", "isMain": true, "sessionId": null }, { "branch": "feat/x", "isMain": false, "sessionId": "s-1" } ] }`)
	roundtrip[TreeCreate](t, `{ "repoId": "r-1", "branch": "feat/y", "baseBranch": "main" }`)
}

func TestChat(t *testing.T) {
	roundtrip[ChatSend](t, `{ "sessionId": "s-1", "harness": "pi", "model": "m-1", "effort": null, "text": "やること" }`)
	m := roundtrip[ChatSend](t, `{ "sessionId": "s-1", "harness": "pi", "model": "m-1", "effort": "high", "text": "修正した発言", "rewindFromSeq": 3 }`)
	if m.RewindFromSeq == nil || *m.RewindFromSeq != 3 {
		t.Fatalf("rewindFromSeq = %v", m.RewindFromSeq)
	}
	// null か省略なら nil になり、書くときは省く
	var n ChatSend
	if err := json.Unmarshal([]byte(`{ "sessionId": "s-1", "harness": "pi", "model": "m-1", "effort": null, "text": "通常発言", "rewindFromSeq": null }`), &n); err != nil {
		t.Fatal(err)
	}
	if n.RewindFromSeq != nil {
		t.Fatal("rewindFromSeq must be nil")
	}
	if strings.Contains(mustMarshal(t, n), "rewindFromSeq") {
		t.Fatal("rewindFromSeq must be omitted when nil")
	}
	roundtrip[ChatChunk](t, `{ "sessionId": "s-1", "runId": "r-1", "part": { "kind": "tool", "toolId": "t-1", "name": "read", "summary": "src/main.rs", "state": "running" } }`)
	roundtrip[ChatDone](t, `{ "sessionId": "s-1", "runId": "r-1", "status": "failed", "error": null, "usage": null, "truncated": false }`)
	roundtrip[ChatDone](t, `{ "sessionId": "s-1", "runId": "r-1", "status": "completed",
		"error": { "code": "INTERNAL", "message": "内部エラー", "details": null }, "usage": { "input": 100, "output": 20 }, "truncated": true }`)
	roundtrip[ShellExit](t, `{ "sessionId": "s-1", "runId": "r-1", "status": "exited", "exitCode": 0, "truncated": false }`)
	roundtrip[ShellExit](t, `{ "sessionId": "s-1", "runId": "r-1", "status": "aborted", "exitCode": null, "truncated": true }`)
	roundtrip[ShellOutputResponse](t, `{ "data": "out", "nextOffset": null }`)
}

func TestFile(t *testing.T) {
	roundtrip[FileListResponse](t, `{ "entries": [ { "name": "src", "kind": "dir" }, { "name": "main.rs", "kind": "file" } ] }`)
	roundtrip[FileReadResponse](t, `{ "path": "src/main.rs", "rev": "ab12", "content": "fn main() {}" }`)
	roundtrip[FileSave](t, `{ "sessionId": "s-1", "path": "src/main.rs", "baseRev": "ab12", "content": "fn main() {}" }`)
	roundtrip[FileChanged](t, `{ "sessionId": "s-1", "changes": [ { "path": "src/main.rs", "rev": "cd34" } ] }`)
}

func TestHist(t *testing.T) {
	roundtrip[HistMessage](t, `{ "seq": 1, "role": "assistant", "kind": "chat", "content": "こんにちは", "harness": "pi", "model": "gpt-5", "effort": "high",
		"status": "complete", "exitCode": null, "outputBytes": null, "outputTruncated": null, "createdAt": "2026-01-01T00:00:00Z",
		"parts": [ { "kind": "text", "text": "こんにちは" } ] }`)
	m := roundtrip[HistMessage](t, `{ "seq": 2, "role": "user", "kind": "shell", "content": "ls", "harness": null, "model": null, "effort": null,
		"status": "failed", "exitCode": 1, "outputBytes": 128, "outputTruncated": false, "createdAt": "2026-01-01T00:00:01Z", "parts": null }`)
	if m.Parts != nil {
		t.Fatal("parts must be nil")
	}
	roundtrip[HistLoadResponse](t, `{ "messages": [], "oldestSeq": null, "hasMore": false }`)
	roundtrip[HistMore](t, `{ "sessionId": "s-1", "beforeSeq": 10, "limit": 50 }`)
}

func TestNilPartsAreNull(t *testing.T) {
	got := mustMarshal(t, HistMessage{Seq: 1, Role: HistRoleUser, Kind: HistKindChat, Status: HistStatusComplete})
	if !strings.Contains(got, `"parts":null`) {
		t.Fatalf("parts must be null: %s", got)
	}
	got = mustMarshal(t, HistMessage{Parts: PartList{}})
	if !strings.Contains(got, `"parts":[]`) {
		t.Fatalf("empty parts must be []: %s", got)
	}
}

func TestIssue(t *testing.T) {
	roundtrip[IssueList](t, `{ "repoIds": ["01J"], "kind": "pull", "state": "open", "assignedToMe": true, "page": 1 }`)
	roundtrip[IssueListResponse](t, `{ "issues": [ { "repoId": "01J", "kind": "issue", "number": 12, "title": "落ちる", "state": "open", "author": "octo",
		"assignees": ["octo"], "labels": [ { "name": "bug", "color": "d73a4a" } ], "comments": 3, "createdAt": "2026-12-01T00:00:00Z",
		"updatedAt": "2026-12-02T00:00:00Z", "url": "https://github.com/o/r/issues/12" } ], "totalCount": 31, "hasMore": true }`)
	roundtrip[IssueGet](t, `{ "repoId": "01J", "number": 12 }`)
	roundtrip[IssueGetResponse](t, `{ "issue": { "repoId": "01J", "kind": "issue", "number": 12, "title": "落ちる", "state": "closed", "author": "ghost",
		"assignees": [], "labels": [], "comments": 1, "createdAt": "2026-12-01T00:00:00Z", "updatedAt": "2026-12-02T00:00:00Z",
		"url": "https://github.com/o/r/issues/12", "body": "# 手順" },
		"comments": [ { "author": "octo", "body": "直しました", "createdAt": "2026-12-02T00:00:00Z" } ], "commentsTruncated": false, "pull": null }`)
	roundtrip[IssueGetResponse](t, `{ "issue": { "repoId": "01J", "kind": "pull", "number": 13, "title": "直す", "state": "open", "author": "octo",
		"assignees": [], "labels": [], "comments": 0, "createdAt": "a", "updatedAt": "b", "url": "https://github.com/o/r/pull/13", "body": "" },
		"comments": [], "commentsTruncated": false,
		"pull": { "base": "main", "head": "fix", "draft": false, "merged": false, "requestedReviewers": ["hubot"],
		  "additions": 3, "deletions": 1, "changedFiles": 1,
		  "files": [ { "path": "a.go", "status": "modified", "additions": 3, "deletions": 1, "patch": "@@ -1 +1 @@" } ], "filesTruncated": false,
		  "reviews": [ { "author": "hubot", "state": "approved", "body": "", "submittedAt": "c" } ] } }`)
	roundtrip[IssueCreate](t, `{ "repoId": "01J", "title": "t", "body": "b" }`)
	roundtrip[IssueCommentCreate](t, `{ "repoId": "01J", "number": 3, "body": "b" }`)
	roundtrip[IssueSetAssignees](t, `{ "repoId": "01J", "number": 3, "assignees": ["octo"] }`)
	roundtrip[IssueAssignableResponse](t, `{ "logins": ["octo"] }`)
	// nil のスライスも [] で出す
	assertSameJSON(t, `{ "issues": [], "totalCount": 0, "hasMore": false }`, mustMarshal(t, IssueListResponse{}))
	assertSameJSON(t, `{ "repoIds": [], "kind": "", "state": "", "assignedToMe": false, "page": 0 }`, mustMarshal(t, IssueList{}))
}
