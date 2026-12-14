// Package harness は AI コーディングの実行系（ハーネス）を共通に扱う。
//
// 仕様は docs/design/03_architecture.md「ハーネス共通」と 05_api.md の `ai.*`・`chat.*`。
// ハーネスごとの違いは interface Harness の実装（下位パッケージ）の中に閉じ込める。
package harness

import (
	"context"
	"errors"
	"fmt"
	"sync"

	"github.com/itiwoja/remoru/internal/protocol"
)

// Harness は AI コーディングの実行系 1 つ。ハーネスを足すときはこれを 1 つ実装する。
type Harness interface {
	// Kind はこのハーネスの種類。
	Kind() protocol.HarnessKind
	// Models は使えるモデルと effort の段階を返す。
	Models(ctx context.Context) ([]protocol.AiModel, error)
	// Commands は cwd で使えるスラッシュコマンド（拡張・テンプレート・スキルなど）を返す。
	// 返すコマンドは `/` を付けて prompt として送れるものだけ。
	Commands(ctx context.Context, cwd string) ([]protocol.AiCommand, error)
	// Resume は cwd の最新の会話 ID を返す。会話が無ければ KindNotFound のエラー。
	Resume(ctx context.Context, cwd string) (string, error)
	// Providers は登録できるプロバイダと、それぞれのクレデンシャルの状態を返す（キーそのものは返さない）。
	Providers(ctx context.Context) (protocol.AiProvidersResponse, error)
	// SaveProvider は組み込みのプロバイダの API キー、またはカスタムのプロバイダをハーネスの保存先に登録する。
	SaveProvider(ctx context.Context, req protocol.AiProviderSave) error
	// DeleteProvider は登録したキー・カスタムのプロバイダを消す。
	DeleteProvider(ctx context.Context, id string) error
	// Login は providerID にアカウントでログインする。進み具合は io.Step で送り、入力は io.Answers から受け取る。
	// 終わるまで戻らない。ctx が終わったら取り消して ctx.Err() を返す。
	// ログインできるプロバイダーは Providers の LoginLabel で示す。
	Login(ctx context.Context, providerID string, io LoginIO) error
	// Usage はこのハーネスに登録されているプロバイダーの使用量（クォータ・残高）を返す。
	// 未登録（KeyStatus == none）のプロバイダーは含めない。
	Usage(ctx context.Context) ([]protocol.AiProviderUsage, error)
	// Start は実行を始める。終わり方によらず Run.Done に 1 回だけ結果が届く。
	Start(req RunRequest) (*Run, error)
}

// LoginIO はログインの進み具合と画面からの入力の中継。
type LoginIO struct {
	// 進み具合（done 以外）を画面へ送る。done は Service が送る
	Step func(protocol.AiLoginStep)
	// 画面からの答え
	Answers <-chan protocol.AiLoginAnswer
}

// RunRequest はハーネスへの 1 回の実行依頼。
type RunRequest struct {
	// 作業ディレクトリ（ワークツリーのパス）
	Cwd string
	// Models が返した ID
	Model string
	// effort の段階名。対応しない・省略なら空
	Effort string
	// ユーザーの入力（Compact のときは使わない）
	Text string
	// 送る代わりに会話を要約する（SessionID の会話が要る）。結果は compaction パートで届く
	Compact bool
	// 要約の方針の指示（Compact のときだけ。空なら無し）
	Instructions string
	// 続きから再開するときのハーネスの会話 ID。初回は空
	SessionID string
}

// Event は実行中に届くもの。SessionID と Part のどちらか一方だけが入る。
type Event struct {
	// ハーネス側の会話 ID が分かった（`harness_sessions` に保存する）
	SessionID string
	// 本文の差分・作業の行・ファイル編集
	Part *protocol.Part
}

// Done は実行の結果。
type Done struct {
	Status protocol.ChatStatus
	// 失敗したときだけ
	Error *protocol.ErrorBody
	// 取れなければ nil
	Usage *protocol.Usage
}

// Completed は正常に終わった結果。
func Completed(u *protocol.Usage) Done { return Done{Status: protocol.ChatStatusCompleted, Usage: u} }

// Aborted は中断された結果。
func Aborted(u *protocol.Usage) Done { return Done{Status: protocol.ChatStatusAborted, Usage: u} }

// Failed は失敗した結果。
func Failed(code protocol.ErrorCode, msg string, u *protocol.Usage) Done {
	return Done{Status: protocol.ChatStatusFailed, Error: &protocol.ErrorBody{Code: code, Message: msg}, Usage: u}
}

// Run は進行中の 1 回の実行。
//
// Events を閉じるまで読み、そのあと Done から結果を 1 つ受け取る。
// 読むのをやめるときは Abort を呼ぶ（送り手が止まらずに残ることはない）。
type Run struct {
	Events <-chan Event
	Done   <-chan Done
	abort  func()
	once   sync.Once
}

// RunWriter は実装側が Run へイベントと結果を送る口。
type RunWriter struct {
	events  chan Event
	done    chan Done
	aborted chan struct{}
}

// EventBuffer はイベントの送り口の長さ。
const EventBuffer = 256

// NewRun は Run と、実装側が使う RunWriter を作る。
func NewRun() (*Run, *RunWriter) {
	w := &RunWriter{events: make(chan Event, EventBuffer), done: make(chan Done, 1), aborted: make(chan struct{})}
	r := &Run{Events: w.events, Done: w.done}
	r.abort = func() { close(w.aborted) }
	return r, w
}

// Abort は中断を求める。何度呼んでもよい。
func (r *Run) Abort() {
	if r.abort != nil {
		r.once.Do(r.abort)
	}
}

// Aborted は中断が求められたら閉じる。
func (w *RunWriter) Aborted() <-chan struct{} { return w.aborted }

// Send はイベントを送る。中断が求められたら送らずに false を返す。
func (w *RunWriter) Send(ev Event) bool {
	select {
	case <-w.aborted:
		return false
	default:
	}
	select {
	case w.events <- ev:
		return true
	case <-w.aborted:
		return false
	}
}

// Finish は Events を閉じて結果を置く。最後に 1 回だけ呼ぶ。
func (w *RunWriter) Finish(d Done) {
	close(w.events)
	w.done <- d
}

// Kind はハーネスのエラーの種類。
type Kind int

const (
	// CLI が PATH に見つからない
	KindCLINotFound Kind = iota + 1
	// 子プロセスを起動できない
	KindSpawn
	// 子プロセスとの入出力に失敗した
	KindIO
	// 応答を解釈できない
	KindProtocol
	// ハーネスがエラーを返した
	KindCommandFailed
	// パラメータが不正
	KindInvalidParam
	// 対象がない
	KindNotFound
	// ハーネスの設定ファイルを読み書きできない
	KindConfig
)

// Error はハーネス操作のエラー。
type Error struct {
	Kind Kind
	Msg  string
	Err  error
}

// Errorf は Error を作る。
func Errorf(k Kind, format string, args ...any) *Error {
	return &Error{Kind: k, Msg: fmt.Sprintf(format, args...)}
}

func (e *Error) Error() string {
	var head string
	switch e.Kind {
	case KindCLINotFound:
		return fmt.Sprintf("ハーネスの CLI（%s）が見つかりません", e.Msg)
	case KindSpawn:
		head = "ハーネスの起動に失敗しました"
	case KindIO:
		head = "ハーネスとの入出力に失敗しました"
	case KindProtocol:
		head = "ハーネスからの応答を解釈できませんでした"
	case KindCommandFailed:
		head = "ハーネスがエラーを返しました"
	case KindInvalidParam:
		head = "パラメータが不正です"
	case KindNotFound:
		head = "対象が見つかりません"
	case KindConfig:
		head = "ハーネスの設定を読み書きできませんでした"
	}
	msg := e.Msg
	if e.Err != nil {
		if msg != "" {
			msg += ": "
		}
		msg += e.Err.Error()
	}
	if msg == "" {
		return head
	}
	return head + ": " + msg
}

func (e *Error) Unwrap() error { return e.Err }

// Code はプロトコルのエラーコード。
func (e *Error) Code() protocol.ErrorCode {
	switch e.Kind {
	case KindInvalidParam:
		return protocol.ErrorCodeInvalidParam
	case KindNotFound:
		return protocol.ErrorCodeNotFound
	case KindConfig:
		return protocol.ErrorCodeInternal
	default:
		return protocol.ErrorCodeHarnessUnavailable
	}
}

// SafeMessage は外部 CLI の出力やトークンを含まない、クライアントへ返してよい文言。
func (e *Error) SafeMessage() string {
	switch e.Kind {
	case KindCLINotFound:
		return "ハーネスの CLI が見つかりません"
	case KindSpawn:
		return "ハーネスの起動に失敗しました"
	case KindIO:
		return "ハーネスとの入出力に失敗しました"
	case KindProtocol:
		return "ハーネスからの応答を解釈できませんでした"
	case KindCommandFailed:
		return "ハーネスのコマンドが失敗しました"
	case KindInvalidParam:
		return "パラメータが不正です"
	case KindNotFound:
		return "対象が見つかりません"
	case KindConfig:
		return "ハーネスの設定を読み書きできませんでした"
	}
	return "ハーネスの処理に失敗しました"
}

// AsError は err を *Error にする。ほかのエラーは入出力の失敗として扱う。
func AsError(err error) *Error {
	var he *Error
	if errors.As(err, &he) {
		return he
	}
	return &Error{Kind: KindIO, Err: err}
}
