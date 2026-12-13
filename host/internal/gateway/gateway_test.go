package gateway

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/coder/websocket"

	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/host/internal/token"
	"github.com/itiwoja/remoru/internal/protocol"
)

const testToken = "test-token"

type fakeInfo struct {
	mu   sync.Mutex
	runs []protocol.ActiveRun
}

func (*fakeInfo) Capabilities(context.Context) []protocol.HarnessKind {
	return []protocol.HarnessKind{protocol.HarnessKindPi}
}
func (f *fakeInfo) ActiveRuns(context.Context) []protocol.ActiveRun {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.runs
}

type server struct {
	t       *testing.T
	gw      *Gateway
	inbound <-chan protocol.Envelope
	st      *store.Store
	srv     *httptest.Server
	info    *fakeInfo
}

func testConfig() Config {
	c := DefaultConfig("9.9.9")
	c.HelloTimeout = 2 * time.Second
	c.SendTimeout = 2 * time.Second
	c.EnqueueTimeout = 500 * time.Millisecond
	return c
}

func newServer(t *testing.T, mod func(*Config), tokens token.Source) *server {
	t.Helper()
	cfg := testConfig()
	if mod != nil {
		mod(&cfg)
	}
	st, err := store.Open(context.Background(), filepath.Join(t.TempDir(), "remoru.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { st.Close() })
	if tokens == nil {
		tokens = token.Token(testToken)
	}
	info := &fakeInfo{}
	gw, in := New(st, tokens, cfg, info)
	mux := http.NewServeMux()
	mux.Handle("GET "+Path, gw)
	srv := httptest.NewServer(mux)
	t.Cleanup(srv.Close)
	return &server{t: t, gw: gw, inbound: in, st: st, srv: srv, info: info}
}

func (s *server) url() string { return "ws" + strings.TrimPrefix(s.srv.URL, "http") + Path }

// client はテスト用のクライアント。読み取りは裏の goroutine で続ける
// （coder/websocket は Read の期限が切れると接続を閉じるため、待ちは msgs の側で行う）。
type client struct {
	t    *testing.T
	ws   *websocket.Conn
	n    int
	msgs chan []byte
	errc chan error
}

func (c *client) pump() {
	for {
		_, b, err := c.ws.Read(context.Background())
		if err != nil {
			c.errc <- err
			return
		}
		c.msgs <- b
	}
}

func (s *server) dial(h http.Header) (*client, *http.Response, error) {
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	ws, resp, err := websocket.Dial(ctx, s.url(), &websocket.DialOptions{HTTPHeader: h})
	if err != nil {
		return nil, resp, err
	}
	ws.SetReadLimit(64 << 20)
	s.t.Cleanup(func() { ws.CloseNow() })
	c := &client{t: s.t, ws: ws, msgs: make(chan []byte, 1024), errc: make(chan error, 1)}
	go c.pump()
	return c, resp, nil
}

func (c *client) send(typ string, data any) string {
	c.t.Helper()
	return c.sendV(protocol.ProtocolVersion, typ, data)
}

func (c *client) sendV(v uint32, typ string, data any) string {
	c.t.Helper()
	c.n++
	id := fmt.Sprintf("c-%d", c.n)
	b, _ := json.Marshal(data)
	env := protocol.Envelope{V: v, ID: id, Type: typ, Data: b}
	raw, _ := json.Marshal(env)
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	if err := c.ws.Write(ctx, websocket.MessageText, raw); err != nil {
		c.t.Fatalf("write %s: %v", typ, err)
	}
	return id
}

var errNoMessage = errors.New("no message")

func (c *client) recvErr(wait time.Duration) (protocol.Envelope, error) {
	var b []byte
	select {
	case b = <-c.msgs:
	default:
		select {
		case b = <-c.msgs:
		case err := <-c.errc:
			// 閉じる前に届いていた分を先に返す
			select {
			case b = <-c.msgs:
				c.errc <- err
			default:
				c.errc <- err
				return protocol.Envelope{}, err
			}
		case <-time.After(wait):
			return protocol.Envelope{}, errNoMessage
		}
	}
	var env protocol.Envelope
	if err := json.Unmarshal(b, &env); err != nil {
		c.t.Fatalf("bad envelope %s: %v", b, err)
	}
	return env, nil
}

func (c *client) recv() protocol.Envelope {
	c.t.Helper()
	env, err := c.recvErr(3 * time.Second)
	if err != nil {
		c.t.Fatalf("recv: %v", err)
	}
	return env
}

// recvSkipStatus は host.status を飛ばして次を受け取る。
func (c *client) recvSkipStatus() protocol.Envelope {
	c.t.Helper()
	for {
		env := c.recv()
		if env.Type != "host.status" {
			return env
		}
	}
}

func (c *client) expectClosed() {
	c.t.Helper()
	for {
		env, err := c.recvErr(3 * time.Second)
		if err != nil {
			if errors.Is(err, errNoMessage) {
				c.t.Fatal("connection was not closed")
			}
			return
		}
		if env.Type != "host.status" {
			c.t.Fatalf("unexpected %s while waiting for close", env.Type)
		}
	}
}

func (c *client) expectNothing(wait time.Duration) {
	c.t.Helper()
	for {
		env, err := c.recvErr(wait)
		if err != nil {
			return
		}
		if env.Type != "host.status" {
			c.t.Fatalf("unexpected message %s %s", env.Type, env.Data)
		}
	}
}

func hello(tok string) protocol.ConnHello {
	return protocol.ConnHello{Token: tok, ClientVersion: "1.0.0", ClientOs: protocol.ClientOsWeb}
}

// connect は hello → welcome → host.status まで済ませる。
func (s *server) connect() (*client, protocol.ConnWelcome) {
	s.t.Helper()
	c, _, err := s.dial(nil)
	if err != nil {
		s.t.Fatal(err)
	}
	id := c.send("conn.hello", hello(testToken))
	w := c.recv()
	if w.Type != "conn.welcome" || w.Ref == nil || *w.Ref != id {
		s.t.Fatalf("welcome = %+v", w)
	}
	var welcome protocol.ConnWelcome
	if err := json.Unmarshal(w.Data, &welcome); err != nil {
		s.t.Fatal(err)
	}
	if st := c.recv(); st.Type != "host.status" {
		s.t.Fatalf("expected host.status, got %s", st.Type)
	}
	return c, welcome
}

func (s *server) waitClients(n uint64) {
	s.t.Helper()
	for range 200 {
		if s.gw.ConnectedClients() == n {
			return
		}
		time.Sleep(10 * time.Millisecond)
	}
	s.t.Fatalf("clients = %d, want %d", s.gw.ConnectedClients(), n)
}

func expectDeny(t *testing.T, env protocol.Envelope, code protocol.ErrorCode) {
	t.Helper()
	if env.Type != "conn.deny" || env.Error == nil || env.Error.Code != code {
		t.Fatalf("expected conn.deny %s, got %+v", code, env)
	}
}

func TestWrongTokenIsDenied(t *testing.T) {
	s := newServer(t, nil, nil)
	c, _, _ := s.dial(nil)
	id := c.send("conn.hello", hello("wrong"))
	env := c.recv()
	expectDeny(t, env, protocol.ErrorCodeAuthFailed)
	if *env.Ref != id {
		t.Fatalf("ref = %v", *env.Ref)
	}
	c.expectClosed()
}

func TestWrongProtocolVersionIsDenied(t *testing.T) {
	s := newServer(t, nil, nil)
	c, _, _ := s.dial(nil)
	c.sendV(2, "conn.hello", hello(testToken))
	expectDeny(t, c.recv(), protocol.ErrorCodeProtocolVersionMismatch)
}

func TestInvalidHelloIsDenied(t *testing.T) {
	s := newServer(t, nil, nil)
	c, _, _ := s.dial(nil)
	c.send("conn.hello", map[string]any{"token": testToken})
	expectDeny(t, c.recv(), protocol.ErrorCodeInvalidParam)
}

func TestTokenFileSourceAppliesReissueAndRevoke(t *testing.T) {
	dir := t.TempDir()
	old, err := token.LoadOrCreate(dir)
	if err != nil {
		t.Fatal(err)
	}
	s := newServer(t, nil, token.FileSource{DataDir: dir})
	try := func(tok string) protocol.Envelope {
		c, _, _ := s.dial(nil)
		c.send("conn.hello", hello(tok))
		return c.recv()
	}
	if env := try(old.Raw()); env.Type != "conn.welcome" {
		t.Fatalf("got %+v", env)
	}
	nt, _ := token.Generate()
	token.Replace(dir, nt)
	expectDeny(t, try(old.Raw()), protocol.ErrorCodeAuthFailed)
	if env := try(nt.Raw()); env.Type != "conn.welcome" {
		t.Fatalf("got %+v", env)
	}
	token.Revoke(dir)
	expectDeny(t, try(nt.Raw()), protocol.ErrorCodeAuthFailed)
	expectDeny(t, try(""), protocol.ErrorCodeAuthFailed)
}

func TestMismatchedOriginIs403(t *testing.T) {
	s := newServer(t, nil, nil)
	_, resp, err := s.dial(http.Header{"Origin": {"http://evil.example"}})
	if err == nil || resp == nil || resp.StatusCode != http.StatusForbidden {
		t.Fatalf("err=%v resp=%v", err, resp)
	}
}

func TestOriginWithDifferentSchemeIsAllowed(t *testing.T) {
	s := newServer(t, nil, nil)
	host := strings.TrimPrefix(s.srv.URL, "http://")
	c, _, err := s.dial(http.Header{"Origin": {"https://" + host}})
	if err != nil {
		t.Fatal(err)
	}
	c.send("conn.hello", hello(testToken))
	if env := c.recv(); env.Type != "conn.welcome" {
		t.Fatalf("got %s", env.Type)
	}
}

func TestHelloTimeoutCloses(t *testing.T) {
	s := newServer(t, func(c *Config) { c.HelloTimeout = 200 * time.Millisecond }, nil)
	c, _, _ := s.dial(nil)
	c.expectClosed()
}

func TestMessagesBeforeHelloAreDroppedAndAfterAreForwarded(t *testing.T) {
	s := newServer(t, nil, nil)
	c, _, _ := s.dial(nil)
	c.send("repo.list", nil)
	c.ws.Write(context.Background(), websocket.MessageText, []byte("not json"))
	c.send("conn.hello", hello(testToken))
	if env := c.recv(); env.Type != "conn.welcome" {
		t.Fatal(env.Type)
	}
	c.send("conn.hello", hello(testToken)) // 重複は捨てる
	id := c.send("repo.list", nil)
	select {
	case env := <-s.inbound:
		if env.ID != id || env.Type != "repo.list" {
			t.Fatalf("forwarded %+v", env)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("nothing forwarded")
	}
	select {
	case env := <-s.inbound:
		t.Fatalf("unexpected %+v", env)
	case <-time.After(100 * time.Millisecond):
	}
}

func TestWelcomeAndHostStatusContents(t *testing.T) {
	s := newServer(t, nil, nil)
	s.info.runs = []protocol.ActiveRun{{RunID: "r1", SessionID: "s1", Kind: protocol.RunKindShell}}
	s.gw.JournalEvent(context.Background(), "repo.updated", map[string]any{"x": 1})
	s.gw.JournalEvent(context.Background(), "repo.updated", map[string]any{"x": 2})
	c, _, _ := s.dial(nil)
	c.send("conn.hello", hello(testToken))
	w := c.recv()
	var welcome protocol.ConnWelcome
	json.Unmarshal(w.Data, &welcome)
	if welcome.HostVersion != "9.9.9" || welcome.CurrentSeq != 2 || len(welcome.Capabilities) != 1 || len(welcome.ActiveRuns) != 1 {
		t.Fatalf("welcome = %+v", welcome)
	}
	if !strings.HasPrefix(w.ID, "h-") || len(w.ID) != 8 {
		t.Fatalf("id = %q", w.ID)
	}
	st := c.recv()
	var hs protocol.HostStatus
	json.Unmarshal(st.Data, &hs)
	if st.Type != "host.status" || hs.ActiveRuns != 1 || hs.Clients != 1 {
		t.Fatalf("status = %s %+v", st.Type, hs)
	}
	s.gw.NotifyStatusChanged()
	if env := c.recv(); env.Type != "host.status" {
		t.Fatalf("expected host.status on change, got %s", env.Type)
	}
}

func TestPeriodicHostStatus(t *testing.T) {
	s := newServer(t, func(c *Config) { c.StatusInterval = 100 * time.Millisecond }, nil)
	c, _ := s.connect()
	if env := c.recv(); env.Type != "host.status" {
		t.Fatal(env.Type)
	}
}

func TestSecondClientSupersedesFirst(t *testing.T) {
	s := newServer(t, nil, nil)
	a, _ := s.connect()
	b, _ := s.connect()
	expectDeny(t, a.recvSkipStatus(), protocol.ErrorCodeSuperseded)
	a.expectClosed()
	s.waitClients(1)
	s.gw.Send(s.gw.Event("test.event", map[string]int{"n": 1}))
	if env := b.recvSkipStatus(); env.Type != "test.event" {
		t.Fatal(env.Type)
	}
	b.ws.Close(websocket.StatusNormalClosure, "")
	s.waitClients(0)
}

func TestMissedPongsDisconnect(t *testing.T) {
	s := newServer(t, func(c *Config) {
		c.PingInterval = 100 * time.Millisecond
		c.MaxMissedPongs = 2
	}, nil)
	s.connectSilent()
	time.Sleep(200 * time.Millisecond)
	s.waitClients(0)
}

// connectSilent は conn.hello だけ送って、あとは何も読まない接続を作る（pong も返さない）。
func (s *server) connectSilent() {
	s.t.Helper()
	raw, _, err := websocket.Dial(context.Background(), s.url(), nil)
	if err != nil {
		s.t.Fatal(err)
	}
	s.t.Cleanup(func() { raw.CloseNow() })
	b, _ := json.Marshal(protocol.Envelope{V: 1, ID: "c-1", Type: "conn.hello", Data: mustJSON(hello(testToken))})
	raw.Write(context.Background(), websocket.MessageText, b)
	s.waitClients(1)
}

func mustJSON(v any) jsontext.Value {
	b, err := json.Marshal(v)
	if err != nil {
		panic(err)
	}
	return b
}

func TestPongsKeepConnectionAlive(t *testing.T) {
	s := newServer(t, func(c *Config) { c.PingInterval = 50 * time.Millisecond }, nil)
	c, _ := s.connect()
	c.expectNothing(500 * time.Millisecond) // 裏で読んでいる間は pong を返す
	if s.gw.ConnectedClients() != 1 {
		t.Fatal("should still be connected")
	}
}

func TestSendWithoutClientIsDropped(t *testing.T) {
	s := newServer(t, nil, nil)
	if s.gw.Send(s.gw.Event("x.y", nil)) {
		t.Fatal("Send should report false without a client")
	}
}

func TestStalledReceiverIsKicked(t *testing.T) {
	s := newServer(t, func(c *Config) {
		c.OutboundCapacity = 1
		c.SendTimeout = 200 * time.Millisecond
	}, nil)
	s.connectSilent()
	big := strings.Repeat("x", 1<<20)
	for range 64 {
		if !s.gw.Send(s.gw.Event("big", map[string]string{"s": big})) {
			break
		}
	}
	s.waitClients(0)
}

func TestInboundFullDisconnectsWithInternal(t *testing.T) {
	s := newServer(t, func(c *Config) {
		c.InboundCapacity = 1
		c.InboundSendTimeout = 200 * time.Millisecond
	}, nil)
	c, _ := s.connect()
	c.send("repo.list", nil)
	c.send("repo.list", nil)
	expectDeny(t, c.recvSkipStatus(), protocol.ErrorCodeInternal)
}

func TestPendingAuthLimit(t *testing.T) {
	s := newServer(t, func(c *Config) { c.MaxPendingAuth = 1 }, nil)
	if _, _, err := s.dial(nil); err != nil {
		t.Fatal(err)
	}
	_, resp, err := s.dial(nil)
	if err == nil || resp == nil || resp.StatusCode != http.StatusServiceUnavailable {
		t.Fatalf("err=%v resp=%v", err, resp)
	}
}

func TestOversizedMessageCloses(t *testing.T) {
	s := newServer(t, func(c *Config) { c.MaxMessageSize = 1024 }, nil)
	c, _ := s.connect()
	c.send("x.y", strings.Repeat("a", 2048))
	c.expectClosed()
}

func TestMessageAtLimitIsAccepted(t *testing.T) {
	s := newServer(t, nil, nil)
	c, _ := s.connect()
	// 13 MiB の上限に近い 1 フレーム（ファイルの上限 10MB を base64 にした大きさ）
	c.send("file.write", map[string]string{"content": strings.Repeat("a", 13<<20-200)})
	select {
	case env := <-s.inbound:
		if env.Type != "file.write" {
			t.Fatal(env.Type)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("not forwarded")
	}
}

func TestLimitType(t *testing.T) {
	env := protocol.Envelope{Type: strings.Repeat("あ", 200)}
	limitType(&env)
	if n := len([]rune(env.Type)); n != maxTypeChars {
		t.Fatalf("len = %d", n)
	}
}

// --- 再同期 ---

func (c *client) resync(lastSeq uint64) string {
	return c.send("conn.resync", protocol.ConnResync{LastSeq: lastSeq})
}

func shellChunk(gw *Gateway, run, data string) protocol.Envelope {
	return gw.Event("shell.chunk", protocol.ShellChunk{SessionID: "s1", RunID: run, Data: data})
}

func expectEvent(t *testing.T, env protocol.Envelope, typ string, seq uint64) {
	t.Helper()
	if env.Type != typ || env.Seq == nil || *env.Seq != seq {
		t.Fatalf("expected %s seq %d, got %s seq %v", typ, seq, env.Type, env.Seq)
	}
}

func expectResyncDone(t *testing.T, env protocol.Envelope, ref string) {
	t.Helper()
	if env.Type != "conn.resync" || env.Ref == nil || *env.Ref != ref || env.Error != nil {
		t.Fatalf("expected resync done for %s, got %+v", ref, env)
	}
}

func chunkIndexOf(t *testing.T, env protocol.Envelope) (string, uint64) {
	t.Helper()
	var d struct {
		Data       string  `json:"data"`
		ChunkIndex *uint64 `json:"chunkIndex"`
	}
	if err := json.Unmarshal(env.Data, &d); err != nil || d.ChunkIndex == nil {
		t.Fatalf("chunk without index: %s", env.Data)
	}
	return d.Data, *d.ChunkIndex
}

func TestResyncReplaysMissedEventsThenCompletion(t *testing.T) {
	s := newServer(t, nil, nil)
	ctx := context.Background()
	for i := range 3 {
		s.gw.JournalEvent(ctx, "repo.updated", map[string]int{"i": i})
	}
	c, w := s.connect()
	if w.CurrentSeq != 3 {
		t.Fatal(w.CurrentSeq)
	}
	id := c.resync(1)
	expectEvent(t, c.recvSkipStatus(), "repo.updated", 2)
	expectEvent(t, c.recvSkipStatus(), "repo.updated", 3)
	expectResyncDone(t, c.recvSkipStatus(), id)
	id = c.resync(3)
	expectResyncDone(t, c.recvSkipStatus(), id)
	c.expectNothing(100 * time.Millisecond)
}

func TestResyncSendsActiveRunChunksAfterCompletion(t *testing.T) {
	s := newServer(t, nil, nil)
	ctx := context.Background()
	s.gw.JournalEvent(ctx, "chat.message", map[string]int{"i": 1})
	s.gw.SendChunk("run-a", shellChunk(s.gw, "run-a", "a0"))
	s.gw.SendChunk("run-b", shellChunk(s.gw, "run-b", "b0"))
	s.gw.SendChunk("run-a", shellChunk(s.gw, "run-a", "a1"))
	c, _ := s.connect()
	id := c.resync(0)
	expectEvent(t, c.recvSkipStatus(), "chat.message", 1)
	expectResyncDone(t, c.recvSkipStatus(), id)
	var got []string
	for range 3 {
		d, idx := chunkIndexOf(t, c.recvSkipStatus())
		got = append(got, fmt.Sprintf("%s:%d", d, idx))
	}
	if strings.Join(got, ",") != "a0:0,a1:1,b0:0" {
		t.Fatalf("chunks = %v", got)
	}
	// 続きのライブ送信は番号が続く。古い番号は捨てる
	s.gw.SendChunk("run-a", shellChunk(s.gw, "run-a", "a2"))
	if d, idx := chunkIndexOf(t, c.recvSkipStatus()); d != "a2" || idx != 2 {
		t.Fatalf("live chunk %s %d", d, idx)
	}
}

func TestResyncSeqTooOld(t *testing.T) {
	s := newServer(t, nil, nil)
	ctx := context.Background()
	s.gw.JournalEvent(ctx, "x.y", nil)
	c, _ := s.connect()
	id := c.resync(5) // 未来の seq
	env := c.recvSkipStatus()
	if env.Type != "conn.resync" || *env.Ref != id || env.Error == nil || env.Error.Code != protocol.ErrorCodeSeqTooOld {
		t.Fatalf("got %+v", env)
	}
}

func TestResyncInvalidData(t *testing.T) {
	s := newServer(t, nil, nil)
	c, _ := s.connect()
	id := c.send("conn.resync", map[string]string{"lastSeq": "x"})
	env := c.recvSkipStatus()
	if env.Type != "conn.resync" || *env.Ref != id || env.Error == nil || env.Error.Code != protocol.ErrorCodeInvalidParam {
		t.Fatalf("got %+v", env)
	}
}

func TestResyncNeverDuplicatesLiveEvents(t *testing.T) {
	s := newServer(t, nil, nil)
	ctx := context.Background()
	s.gw.JournalEvent(ctx, "x.y", nil) // seq 1（接続前）
	c, _ := s.connect()
	s.gw.JournalEvent(ctx, "x.y", nil) // seq 2（ライブ）
	expectEvent(t, c.recvSkipStatus(), "x.y", 2)
	id := c.resync(0)
	expectEvent(t, c.recvSkipStatus(), "x.y", 1)
	expectResyncDone(t, c.recvSkipStatus(), id)
	s.gw.JournalEvent(ctx, "x.y", nil)
	expectEvent(t, c.recvSkipStatus(), "x.y", 3)
	c.expectNothing(100 * time.Millisecond)
}

func TestRunEndDiscardsChunkBuffer(t *testing.T) {
	s := newServer(t, nil, nil)
	ctx := context.Background()
	s.gw.SendChunk("run-a", shellChunk(s.gw, "run-a", "a0"))
	s.gw.SendChunk("run-b", shellChunk(s.gw, "run-b", "b0"))
	s.gw.JournalEvent(ctx, "shell.exit", protocol.ShellExit{SessionID: "s1", RunID: "run-a", Status: protocol.ShellExitStatusExited})
	c, _ := s.connect()
	id := c.resync(0)
	expectEvent(t, c.recvSkipStatus(), "shell.exit", 1)
	expectResyncDone(t, c.recvSkipStatus(), id)
	if d, _ := chunkIndexOf(t, c.recvSkipStatus()); d != "b0" {
		t.Fatal(d)
	}
	c.expectNothing(100 * time.Millisecond)
	if s.gw.chunks.runs["run-a"] != nil {
		t.Fatal("finished run buffer should be gone")
	}
	// ライブで終わった実行も貯めを捨てる
	s.gw.JournalEvent(ctx, "shell.exit", protocol.ShellExit{SessionID: "s1", RunID: "run-b", Status: protocol.ShellExitStatusExited})
	expectEvent(t, c.recvSkipStatus(), "shell.exit", 2)
	for range 100 {
		s.gw.chunks.mu.Lock()
		n := len(s.gw.chunks.runs)
		s.gw.chunks.mu.Unlock()
		if n == 0 {
			return
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatal("run-b buffer should be gone")
}

func TestChunkBufferCaps(t *testing.T) {
	var b chunkBuffers
	b.runs = map[string]*runChunks{}
	env := func(n int) protocol.Envelope {
		return protocol.Envelope{Type: "shell.chunk", Data: jsontext.Value(`"` + strings.Repeat("x", n) + `"`)}
	}
	for range 10 {
		b.add("a", env(1000), 3500, 1<<20)
	}
	snap := b.snapshot()
	if len(snap) != 1 || len(snap[0].entries) >= 10 || snap[0].entries[len(snap[0].entries)-1].index != 9 || !b.truncated("a") {
		t.Fatalf("run cap: %d entries truncated=%v", len(snap[0].entries), b.truncated("a"))
	}
	// 全体の上限を超えたら古い実行から捨てる
	var c chunkBuffers
	c.runs = map[string]*runChunks{}
	c.add("old", env(1000), 1<<20, 2500)
	c.add("new", env(1000), 1<<20, 2500)
	c.add("new", env(1000), 1<<20, 2500)
	if len(c.runs["old"].entries) != 0 || !c.truncated("old") || c.truncated("new") {
		t.Fatalf("total cap evicted wrong run")
	}
	c.remove("old")
	c.remove("new")
	if c.totalBytes != 0 {
		t.Fatalf("totalBytes = %d", c.totalBytes)
	}
}

func TestConcurrentJournalEventsArriveInOrder(t *testing.T) {
	s := newServer(t, nil, nil)
	c, _ := s.connect()
	var wg sync.WaitGroup
	for range 8 {
		wg.Go(func() {
			for range 10 {
				if _, err := s.gw.JournalEvent(context.Background(), "x.y", nil); err != nil {
					t.Error(err)
				}
			}
		})
	}
	wg.Wait()
	for want := uint64(1); want <= 80; want++ {
		expectEvent(t, c.recvSkipStatus(), "x.y", want)
	}
}

func TestEnvelopeWithoutDataIsNull(t *testing.T) {
	s := newServer(t, nil, nil)
	b, err := json.Marshal(s.gw.Event("x.y", nil))
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(b), `"data":null`) {
		t.Fatalf("%s", b)
	}
}
