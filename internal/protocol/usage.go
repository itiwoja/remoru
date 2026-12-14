package protocol

// 05「AI・チャット・シェル」の `ai.usage` の data。

// AiUsage は `ai.usage` の data。
type AiUsage struct {
	// 取得するハーネス。省略・null なら利用可能なすべてのハーネス
	Harness *HarnessKind `json:"harness,omitzero" tstype:"HarnessKind | null"`
	// true ならホスト側のキャッシュを使わず取り直す
	Force bool `json:"force,omitzero"`
}

// AiUsageStatus はプロバイダーの使用量取得の状態。
type AiUsageStatus string

const (
	// 使用量を取得できた
	AiUsageStatusOK AiUsageStatus = "ok"
	// このプロバイダー／認証方式は使用量の取得に対応していない
	AiUsageStatusUnsupported AiUsageStatus = "unsupported"
	// 取得に失敗した（期限切れ・レート制限・通信失敗など）
	AiUsageStatusError AiUsageStatus = "error"
)

// AiUsageWindow は時間枠ベースのクォータ（5時間枠・週間枠・月間枠など）。
type AiUsageWindow struct {
	// 枠の識別子（例: "5h", "weekly", "monthly", "gemini-5h", "premium_interactions"）
	ID string `json:"id"`
	// 画面に出す枠の名前
	Label string `json:"label"`
	// グループ名（Antigravity のモデルグループなど）。無ければ null
	Group *string `json:"group" tstype:"string | null,required"`
	// 使用率（0〜100）。計算できなければ null
	UsedPercent *float64 `json:"usedPercent" tstype:"number | null,required"`
	// 残量率（0〜100）。計算できなければ null
	RemainingPercent *float64 `json:"remainingPercent" tstype:"number | null,required"`
	// リセット時刻（RFC3339 UTC）。無ければ null
	ResetsAt *string `json:"resetsAt" tstype:"string | null,required"`
	// 枠の上限数（Copilot の entitlement など）。無ければ null
	Limit *float64 `json:"limit" tstype:"number | null,required"`
	// 枠の残数（Copilot の remaining など）。無ければ null
	Remaining *float64 `json:"remaining" tstype:"number | null,required"`
	// 制限に達しているか
	LimitReached bool `json:"limitReached"`
}

// AiUsageBalance はクレジット残高・利用額（OpenRouter・DeepSeek・Moonshot・Claude extra_usage など）。
type AiUsageBalance struct {
	// 通貨コード（例: "USD", "CNY"）。不明なら空
	Currency string `json:"currency"`
	// 残高。取れなければ null
	Remaining *float64 `json:"remaining" tstype:"number | null,required"`
	// 上限。無制限・不明なら null
	Limit *float64 `json:"limit" tstype:"number | null,required"`
	// 使用済み額（累計または期間内）。取れなければ null
	Used *float64 `json:"used" tstype:"number | null,required"`
	// 日次使用額。取れなければ null
	UsedDaily *float64 `json:"usedDaily" tstype:"number | null,required"`
	// 週次使用額。取れなければ null
	UsedWeekly *float64 `json:"usedWeekly" tstype:"number | null,required"`
	// 月次使用額。取れなければ null
	UsedMonthly *float64 `json:"usedMonthly" tstype:"number | null,required"`
	// 上限リセット周期（"daily" / "weekly" / "monthly" など）。無ければ null
	ResetPeriod *string `json:"resetPeriod" tstype:"string | null,required"`
}

// AiProviderUsage は登録済みプロバイダー 1 件の使用量。
type AiProviderUsage struct {
	Harness    HarnessKind   `json:"harness"`
	ProviderID string        `json:"providerId"`
	Name       string        `json:"name"`
	KeyStatus  AiKeyStatus   `json:"keyStatus"`
	Status     AiUsageStatus `json:"status"`
	// プラン名・ティア名（"pro", "plus", "lite" など）。取れなければ null
	Plan *string `json:"plan" tstype:"string | null,required"`
	// クォータ枠の一覧（無ければ空配列）
	Windows []AiUsageWindow `json:"windows"`
	// クレジット残高・利用額（無ければ null）
	Balance *AiUsageBalance `json:"balance" tstype:"AiUsageBalance | null,required"`
	// 取得した時刻（RFC3339 UTC）
	FetchedAt string `json:"fetchedAt"`
	// エラー時の安全な文言（キーやトークンを含まない）。正常時は null
	Error *string `json:"error" tstype:"string | null,required"`
}

// AiUsageResponse は `ai.usage` の応答の data。
type AiUsageResponse struct {
	Providers []AiProviderUsage `json:"providers"`
}
