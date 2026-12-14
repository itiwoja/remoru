import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import indexHtml from "../index.html?raw";
import type { AiProviderUsage, AiUsageResponse, AiUsageWindow } from "../src/protocol.gen";
import { t } from "../src/core";
import { initUi, type UiClient, type UiController } from "../src/layout";
import { formatDuration, usedPercentOf } from "../src/layout/usage-pane";

function loadBody(): void {
  const match = indexHtml.match(/<body[^>]*>([\s\S]*?)<\/body>/i);
  document.body.innerHTML = (match ? match[1] : indexHtml).replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, "");
  document.documentElement.lang = "ja";
}

async function flush(): Promise<void> {
  for (let i = 0; i < 5; i++) await Promise.resolve();
}

const NOW = Date.parse("2026-12-14T06:00:00Z");

function win(extra: Partial<AiUsageWindow>): AiUsageWindow {
  return {
    id: "5h",
    label: "5 時間枠",
    group: null,
    usedPercent: null,
    remainingPercent: null,
    resetsAt: null,
    limit: null,
    remaining: null,
    limitReached: false,
    ...extra,
  };
}

const claude: AiProviderUsage = {
  harness: "claude-code",
  providerId: "anthropic",
  name: "Anthropic",
  keyStatus: "oauth",
  status: "ok",
  plan: "max",
  windows: [
    win({ id: "5h", label: "5 時間枠", usedPercent: 42.4, resetsAt: "2026-12-14T09:12:00Z" }),
    win({ id: "weekly", label: "週間枠", usedPercent: 100, limitReached: true, resetsAt: "2026-12-16T06:00:00Z" }),
  ],
  balance: null,
  fetchedAt: "2026-12-14T05:59:00Z",
  error: null,
};
const openrouter: AiProviderUsage = {
  harness: "pi",
  providerId: "openrouter",
  name: "<b>OpenRouter</b>",
  keyStatus: "api_key",
  status: "ok",
  plan: null,
  windows: [],
  balance: {
    currency: "USD",
    remaining: 12.5,
    limit: 50,
    used: 37.5,
    usedDaily: 1.25,
    usedWeekly: null,
    usedMonthly: null,
    resetPeriod: "monthly",
  },
  fetchedAt: "2026-12-14T05:58:00Z",
  error: null,
};
const copilot: AiProviderUsage = {
  ...openrouter,
  providerId: "github-copilot",
  name: "GitHub Copilot",
  keyStatus: "oauth",
  balance: null,
  windows: [win({ id: "premium_interactions", label: "Premium", limit: 300, remaining: 240 })],
};
const deepseek: AiProviderUsage = { ...openrouter, providerId: "deepseek", name: "DeepSeek", status: "unsupported", balance: null };
const broken: AiProviderUsage = {
  ...openrouter,
  providerId: "moonshot",
  name: "Moonshot AI",
  status: "error",
  balance: null,
  error: "使用量 API がタイムアウトしました",
};

function card(id: string): HTMLElement {
  return document.querySelector<HTMLElement>(`.usage-card[data-provider="${id}"]`)!;
}

describe("SCR-017 使用量（設定のタブ）", () => {
  let ui: UiController | null = null;

  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
    vi.setSystemTime(NOW);
    localStorage.clear();
    loadBody();
  });

  afterEach(() => {
    ui?.destroy();
    ui = null;
    document.body.innerHTML = "";
    vi.useRealTimers();
  });

  function open(client: UiClient, harnesses: ReadonlyArray<"pi" | "claude-code" | "antigravity"> = ["pi", "claude-code"]) {
    ui = initUi({ client, getHarnesses: () => harnesses });
    ui.setConnected(true);
    ui.openSettingsModal(null, "usage");
  }

  it("ハーネスごとに分け、枠のバー・残り時間・残高を描き、ホストの文字列は HTML として解釈しない", async () => {
    const getUsage = vi.fn().mockResolvedValue({ providers: [claude, openrouter, copilot] } satisfies AiUsageResponse);
    open({ getUsage });
    expect(document.getElementById("pane-usage")!.hidden).toBe(false);
    expect(document.getElementById("usageStatusText")!.textContent).toBe(t("ja", "usage.loading"));
    await flush();

    expect(getUsage).toHaveBeenCalledWith({});
    expect(document.getElementById("usageStatus")!.hidden).toBe(true);
    // getHarnesses の順に見出しを出す
    const headings = [...document.querySelectorAll(".usage-harness")].map((h) => h.textContent);
    expect(headings).toEqual(["Pi", "Claude Code"]);

    const c = card("anthropic");
    expect(c.querySelector(".usage-badge")!.textContent).toBe("max");
    const five = c.querySelector<HTMLElement>('[data-window="5h"]')!;
    expect(five.dataset.level).toBe("normal");
    expect(five.querySelector(".usage-window-value")!.textContent).toBe("42% 使用");
    expect(five.querySelector('[role="progressbar"]')!.getAttribute("aria-valuenow")).toBe("42");
    expect(five.querySelector<HTMLElement>(".usage-bar-fill")!.style.width).toBe("42.4%");
    expect(five.querySelector(".usage-window-reset")!.textContent).toBe("3時間12分後にリセット");
    const weekly = c.querySelector<HTMLElement>('[data-window="weekly"]')!;
    expect(weekly.dataset.level).toBe("full");
    expect(weekly.querySelector(".usage-window-value")!.textContent).toBe(t("ja", "usage.limitReached"));
    expect(weekly.querySelector(".usage-window-reset")!.textContent).toBe("2日0時間後にリセット");

    const or = card("openrouter");
    expect(or.querySelector(".provider-name")!.textContent).toBe("<b>OpenRouter</b>");
    expect(or.querySelector("b")).toBeNull();
    const balance = or.querySelector(".usage-balance")!.textContent!;
    expect(balance).toContain("$12.50");
    expect(balance).toContain("$50.00");
    expect(balance).toContain("今日 $1.25");
    expect(balance).toContain("累計 $37.50");
    expect(balance).toContain(t("ja", "usage.resetMonthly"));

    // limit・remaining から使用率を出す
    const premium = card("github-copilot").querySelector<HTMLElement>('[data-window="premium_interactions"]')!;
    expect(premium.querySelector(".usage-window-value")!.textContent).toBe("20% 使用");
    expect(premium.querySelector(".usage-window-count")!.textContent).toBe("残り 240 / 300");

    // いちばん古い取得時刻を出す
    expect(document.getElementById("usageFetched")!.hidden).toBe(false);
  });

  it("未対応・取得失敗・空を出し分ける。失敗のホストの文言は title にだけ出す", async () => {
    const getUsage = vi.fn().mockResolvedValue({ providers: [deepseek, broken] });
    open({ getUsage }, ["pi"]);
    await flush();

    // ハーネスが 1 つなら見出しは出さない
    expect(document.querySelector(".usage-harness")).toBeNull();
    expect(card("deepseek").querySelector(".usage-badge")!.textContent).toBe(t("ja", "usage.statusUnsupported"));
    expect(card("deepseek").querySelector(".usage-note")!.textContent).toBe(t("ja", "usage.unsupported"));
    const note = card("moonshot").querySelector<HTMLElement>(".usage-note")!;
    expect(note.textContent).toBe(t("ja", "usage.error"));
    expect(note.title).toBe("使用量 API がタイムアウトしました");

    getUsage.mockResolvedValue({ providers: [] });
    document.getElementById("usageRefreshBtn")!.click();
    await flush();
    expect(document.getElementById("usageList")!.textContent).toBe(t("ja", "usage.empty"));
  });

  it("「更新」は force で取り直し、読み込み中は押せない。失敗したら文言を出す", async () => {
    const getUsage = vi.fn().mockResolvedValue({ providers: [claude] });
    open({ getUsage });
    await flush();

    let resolve!: (v: AiUsageResponse) => void;
    getUsage.mockReturnValueOnce(new Promise<AiUsageResponse>((r) => (resolve = r)));
    const btn = document.getElementById("usageRefreshBtn") as HTMLButtonElement;
    btn.click();
    expect(getUsage).toHaveBeenLastCalledWith({ force: true });
    expect(btn.disabled).toBe(true);
    expect(btn.textContent).toBe(t("ja", "usage.refreshing"));
    // 取り直している間も前の結果は残す
    expect(card("anthropic")).not.toBeNull();
    resolve({ providers: [openrouter] });
    await flush();
    expect(btn.disabled).toBe(false);
    expect(card("anthropic")).toBeNull();
    expect(card("openrouter")).not.toBeNull();

    getUsage.mockRejectedValueOnce(new Error("boom"));
    btn.click();
    await flush();
    expect(document.getElementById("usageStatus")!.hidden).toBe(false);
    expect(document.getElementById("usageStatusText")!.textContent).toBe(t("ja", "usage.loadFailed"));
  });

  it("切断中は読まずに案内を出し、つながったら読む。開いている間は残り時間を描き直す", async () => {
    const getUsage = vi.fn().mockResolvedValue({ providers: [claude] });
    ui = initUi({ client: { getUsage }, getHarnesses: () => ["claude-code"] });
    ui.openSettingsModal(null, "usage");
    await flush();
    expect(getUsage).not.toHaveBeenCalled();
    expect(document.getElementById("usageStatusText")!.textContent).toBe(t("ja", "usage.offline"));
    expect((document.getElementById("usageRefreshBtn") as HTMLButtonElement).hidden).toBe(true);

    ui.setConnected(true);
    await flush();
    expect(getUsage).toHaveBeenCalledTimes(1);
    const reset = () => card("anthropic").querySelector('[data-window="5h"] .usage-window-reset')!.textContent;
    expect(reset()).toBe("3時間12分後にリセット");
    vi.advanceTimersByTime(60_000);
    expect(reset()).toBe("3時間11分後にリセット");
  });

  it("使用率と残り時間の計算", () => {
    expect(usedPercentOf(win({ usedPercent: 120 }))).toBe(100);
    expect(usedPercentOf(win({ remainingPercent: 70 }))).toBe(30);
    expect(usedPercentOf(win({ limit: 0, remaining: 0 }))).toBeNull();
    expect(usedPercentOf(win({}))).toBeNull();
    const msg = (k: Parameters<typeof t>[1]) => t("en", k);
    expect(formatDuration(30_000, msg)).toBe("1m");
    expect(formatDuration(59 * 60_000, msg)).toBe("59m");
    expect(formatDuration(90 * 60_000, msg)).toBe("1h 30m");
    expect(formatDuration(26 * 3600_000, msg)).toBe("1d 2h");
  });
});
