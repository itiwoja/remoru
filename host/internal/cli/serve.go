package cli

import (
	"context"
	"errors"
	"flag"
	"github.com/itiwoja/remoru/host/internal/attach"
	"io"
	"log/slog"
	"net"
	"net/http"
	"net/netip"
	"os"
	"os/signal"
	"path/filepath"
	"strconv"
	"syscall"
	"time"

	"github.com/itiwoja/remoru/host/internal/dispatch"
	"github.com/itiwoja/remoru/host/internal/filesvc"
	"github.com/itiwoja/remoru/host/internal/gateway"
	"github.com/itiwoja/remoru/host/internal/gitops"
	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/host/internal/harness/antigravity"
	"github.com/itiwoja/remoru/host/internal/harness/claudecode"
	"github.com/itiwoja/remoru/host/internal/harness/pi"
	"github.com/itiwoja/remoru/host/internal/issues"
	"github.com/itiwoja/remoru/host/internal/session"
	"github.com/itiwoja/remoru/host/internal/shell"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/host/internal/token"
	"github.com/itiwoja/remoru/host/internal/webui"
	"github.com/itiwoja/remoru/internal/protocol"
	"github.com/itiwoja/remoru/web"
)

// journalPruneInterval はジャーナル（7 日保持）を掃除する間隔。起動直後にも 1 回行う。
const journalPruneInterval = time.Hour

// Serve は `remoru host serve`：127.0.0.1 と Tailscale の IPv4 で待ち受ける。
func Serve(args []string, env Env, version string, stderr io.Writer) int {
	fs := flag.NewFlagSet("remoru host serve", flag.ContinueOnError)
	fs.SetOutput(stderr)
	if err := fs.Parse(args); err != nil {
		return 2
	}
	slog.SetDefault(slog.New(slog.NewTextHandler(stderr, &slog.HandlerOptions{Level: env.LogLevel()})))
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	if err := serve(ctx, env, version); err != nil {
		slog.Error("serve を続けられません", "error", err)
		return 1
	}
	return 0
}

func serve(ctx context.Context, env Env, version string) error {
	port, err := env.Port()
	if err != nil {
		return err
	}
	dir, err := env.DataDir()
	if err != nil {
		return err
	}
	// トークンが無ければ作る。失効済みなら再発行を促して止まる
	if _, err := token.LoadOrCreate(dir); err != nil {
		return err
	}
	st, err := store.Open(ctx, filepath.Join(dir, DBFileName))
	if err != nil {
		return err
	}
	defer st.Close()
	if n, err := st.RecoverRunningMessages(ctx); err != nil {
		return err
	} else if n > 0 {
		slog.Warn("前回の終了時に実行中だったメッセージを interrupted に直しました", "count", n)
	}
	go pruneJournal(ctx, st)

	dc := dispatch.New(st, nil)
	dc.Attach = attach.Dir{Root: filepath.Join(dir, "attachments")}
	shells := shell.New(dc)
	// ハーネスは Pi・Claude Code・Antigravity。並びはモデルのメニューの並び
	ai := harness.NewService(dc, pi.New(), claudecode.New(), antigravity.New())
	chat := session.NewChat(dc, ai)
	gw, inbound := gateway.New(st, token.FileSource{DataDir: dir}, gateway.DefaultConfig(version), hostInfo{shells, chat, ai})
	dc.Out = gw
	watcher := filesvc.NewWatcher()
	dc.Watcher = watcher
	git := gitops.New(dc)
	if n, err := git.RecoverInterruptedClones(ctx); err != nil {
		slog.Error("中断された clone を直せません", "error", err)
	} else if n > 0 {
		slog.Warn("前回の終了時に clone 中だったリポジトリを failed にしました", "count", n)
	}
	d := session.NewDispatcher(dc)
	d.Serial("repo", git)
	d.Serial("tree", git)
	d.Parallel("shell", shells)
	d.Parallel("file", filesvc.New(dc, watcher))
	d.Parallel("ai", ai)
	// GitHub を待つので repo.* の列には並べない
	d.Parallel("issue", issues.New(dc))
	// chat.send は履歴の作成から実行の登録までを削除と順に並べる。chat.abort はその場で処理する
	d.SerialType("chat.send", chat)
	d.SerialType("chat.compact", chat)
	d.Parallel("chat", chat)
	d.Parallel("hist", session.NewHist(dc))
	go d.Run(ctx, inbound)

	ui := webui.New(web.Dist())
	if !ui.HasIndex() {
		slog.Warn("web/dist に index.html がありません。`cd web && npm run build` のあとにビルドし直してください")
	}
	handler := Handler(gw, ui)

	addrs := append([]netip.Addr{netip.MustParseAddr("127.0.0.1")}, tailscaleIPv4s()...)
	var listeners []net.Listener
	for _, a := range addrs {
		l, err := net.Listen("tcp", net.JoinHostPort(a.String(), strconv.Itoa(port)))
		if err != nil {
			for _, x := range listeners {
				x.Close()
			}
			return err
		}
		listeners = append(listeners, l)
	}
	srv := &http.Server{
		Handler:           handler,
		ReadHeaderTimeout: 10 * time.Second,
		BaseContext:       func(net.Listener) context.Context { return ctx },
	}
	errc := make(chan error, len(listeners))
	for _, l := range listeners {
		slog.Info("待ち受けを始めました", "addr", l.Addr().String(), "dataDir", dir)
		go func() { errc <- srv.Serve(l) }()
	}
	select {
	case <-ctx.Done():
	case err := <-errc:
		if !errors.Is(err, http.ErrServerClosed) {
			srv.Close()
			return err
		}
	}
	sctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	srv.Shutdown(sctx)
	return nil
}

// hostInfo は conn.welcome と host.status に載せる情報。
type hostInfo struct {
	shells *shell.Runner
	chat   *session.Chat
	ai     *harness.Service
}

func (h hostInfo) Capabilities(context.Context) []protocol.HarnessKind { return h.ai.Kinds() }
func (h hostInfo) ActiveRuns(context.Context) []protocol.ActiveRun {
	return append(h.shells.ActiveRuns(), h.chat.ActiveRuns()...)
}

// Handler は WebSocket（/remoru）と Web の配信をまとめ、すべての応答にセキュリティのヘッダを付ける。
func Handler(gw *gateway.Gateway, ui *webui.Server) http.Handler {
	mux := http.NewServeMux()
	mux.Handle("GET "+gateway.Path, gw)
	ui.Register(mux)
	return webui.SecurityHeaders(mux)
}

func pruneJournal(ctx context.Context, st *store.Store) {
	t := time.NewTicker(journalPruneInterval)
	defer t.Stop()
	for {
		if _, err := st.PruneJournal(ctx, time.Now().UnixMilli()); err != nil && ctx.Err() == nil {
			slog.Error("ジャーナルの掃除に失敗しました", "error", err)
		}
		select {
		case <-ctx.Done():
			return
		case <-t.C:
		}
	}
}
