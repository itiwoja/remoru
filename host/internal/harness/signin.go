package harness

import (
	"context"

	"github.com/itiwoja/remoru/internal/protocol"
)

// SigninBeginResult は SigninBegin の結果。
type SigninBeginResult struct {
	// すでにサインイン済みで、ログインを始めなかった
	AlreadySignedIn bool
	// ログインを始めた
	Pending *Pending
}

// Pending はバックグラウンドで進むログイン。
type Pending struct {
	// クライアントへすぐ返す認証 URL・デバイスコード・有効期限
	Response protocol.AiSigninBeginResponse
	// 完了・期限切れ・失敗・中断のどれかが 1 回だけ届く
	Done <-chan SigninOutcome
	// 手動の認証コード（`code#state`・コールバック URL）を受け付けるときだけ
	Code CodeSubmitter
}

// CodeSubmitter は進行中のログインへ認証コードを渡す。
type CodeSubmitter func(ctx context.Context, code string) error

// OutcomeKind はログインの終わり方。
type OutcomeKind int

const (
	SigninCompleted OutcomeKind = iota + 1
	// 認証 URL の有効期限が切れた（INVALID_PARAM）
	SigninExpired
	// 失敗した（Msg はトークンを含まない）
	SigninFailed
	// 新しいログインの開始や終了で止められた
	SigninCancelled
)

// SigninOutcome はログインの結果。
type SigninOutcome struct {
	Kind OutcomeKind
	Msg  string
}
