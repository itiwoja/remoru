import { errorMessageKey, extractErrorBody, formatHarnessName, formatTemplate, type Key, type Lang, setErrorText } from "../core";
import type { AiKeyStatus, AiProviderUsage, AiUsageBalance, AiUsageWindow, HarnessKind } from "../protocol.gen";
import { getEl, setText } from "./dom";
import type { UiClient } from "./types";

/**
 * SCR-017 使用量（設定のタブ）：登録済みプロバイダーのクォータ枠とクレジット残高を `ai.usage` で読んで並べる。
 * 開くたびに読み（ホストが短時間キャッシュする）、「更新」は `force: true` で取り直す。
 */

export interface UsagePane {
  /** タブが見えたとき（読み直す） */
  show(): void;
  /** タブが隠れたとき */
  hide(): void;
  setConnected(connected: boolean): void;
  applyI18n(): void;
}

export interface UsagePaneOptions {
  signal: AbortSignal;
  client: UiClient;
  msg: (key: Key) => string;
  getLang: () => Lang;
  isConnected: () => boolean;
  getHarnesses?: () => ReadonlyArray<HarnessKind>;
}

/** リセットまでの残り時間を描き直す間隔 */
const TICK_MS = 60_000;
/** この使用率から注意の色にする */
const WARN_PERCENT = 80;

const KEY_STATUS_KEYS: Record<AiKeyStatus, Key> = {
  api_key: "provider.statusApiKey",
  oauth: "provider.statusOauth",
  env: "provider.statusEnv",
  none: "provider.statusNone",
};

const RESET_PERIOD_KEYS: Record<string, Key> = {
  daily: "usage.resetDaily",
  weekly: "usage.resetWeekly",
  monthly: "usage.resetMonthly",
};

export function mountUsagePane(options: UsagePaneOptions): UsagePane {
  const { signal, client, msg } = options;

  const statusEl = getEl<HTMLElement>("usageStatus");
  const statusTextEl = getEl<HTMLElement>("usageStatusText");
  const refreshBtn = getEl<HTMLButtonElement>("usageRefreshBtn");
  const fetchedEl = getEl<HTMLElement>("usageFetched");
  const listEl = getEl<HTMLElement>("usageList");

  let visible = false;
  let connected = options.isConnected();
  let providers: AiProviderUsage[] | null = null;
  let loading = false;
  let loadError: { text: string; raw: string | null } | null = null;
  let loadSeq = 0;
  let tick: ReturnType<typeof setInterval> | null = null;

  function canUse(): boolean {
    return connected && Boolean(client.getUsage);
  }

  async function load(force: boolean): Promise<void> {
    if (!canUse() || !client.getUsage) {
      render();
      return;
    }
    const seq = ++loadSeq;
    loading = true;
    loadError = null;
    render();
    try {
      const res = await client.getUsage(force ? { force: true } : {});
      if (signal.aborted || seq !== loadSeq) return;
      providers = res.providers;
    } catch (err) {
      if (signal.aborted || seq !== loadSeq) return;
      const body = options.isConnected() ? extractErrorBody(err) : null;
      loadError = {
        text: body ? msg(errorMessageKey(body.code)) : msg("usage.loadFailed"),
        raw: body?.message ?? null,
      };
    } finally {
      if (seq === loadSeq) {
        loading = false;
        render();
      }
    }
  }

  function startTick(): void {
    if (tick !== null) return;
    tick = setInterval(() => render(), TICK_MS);
  }

  function stopTick(): void {
    if (tick === null) return;
    clearInterval(tick);
    tick = null;
  }

  // ---------- 書式 ----------

  function lang(): Lang {
    return options.getLang();
  }

  function formatCount(n: number): string {
    return new Intl.NumberFormat(lang(), { maximumFractionDigits: 2 }).format(n);
  }

  function formatAmount(n: number, currency: string): string {
    const code = currency.trim().toUpperCase();
    if (/^[A-Z]{3}$/.test(code)) {
      try {
        return new Intl.NumberFormat(lang(), { style: "currency", currency: code }).format(n);
      } catch {
        // 知らない通貨コードは数字＋コードで出す
      }
    }
    const num = new Intl.NumberFormat(lang(), { minimumFractionDigits: 2, maximumFractionDigits: 2 }).format(n);
    return code ? `${num} ${code}` : num;
  }

  function formatDateTime(iso: string): string {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return iso;
    return d.toLocaleString(lang(), { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
  }

  function formatTime(iso: string): string {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return iso;
    return d.toLocaleTimeString(lang(), { hour: "2-digit", minute: "2-digit" });
  }

  // ---------- 描画 ----------

  function el<K extends keyof HTMLElementTagNameMap>(tag: K, cls: string, text?: string): HTMLElementTagNameMap[K] {
    const e = document.createElement(tag);
    e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  }

  function windowRow(w: AiUsageWindow): HTMLElement {
    const used = usedPercentOf(w);
    const level = w.limitReached || (used !== null && used >= 100) ? "full" : used !== null && used >= WARN_PERCENT ? "warn" : "normal";
    const row = el("div", "usage-window");
    row.dataset.window = w.id;
    row.dataset.level = level;
    const label = w.group ? `${w.group} · ${w.label}` : w.label;

    const head = el("div", "usage-window-head");
    const labelEl = el("span", "usage-window-label", label);
    labelEl.title = label;
    const valueText = w.limitReached
      ? msg("usage.limitReached")
      : used !== null
        ? formatTemplate(msg("usage.used"), { percent: String(Math.round(used)) })
        : "";
    head.append(labelEl, el("span", "usage-window-value", valueText));
    row.append(head);

    if (used !== null) {
      const bar = el("div", "usage-bar");
      bar.setAttribute("role", "progressbar");
      bar.setAttribute("aria-label", label);
      bar.setAttribute("aria-valuemin", "0");
      bar.setAttribute("aria-valuemax", "100");
      bar.setAttribute("aria-valuenow", String(Math.round(used)));
      const fill = el("span", "usage-bar-fill");
      fill.style.width = `${used}%`;
      bar.append(fill);
      row.append(bar);
    }

    const foot: HTMLElement[] = [];
    if (w.remaining !== null) {
      foot.push(
        el(
          "span",
          "usage-window-count",
          w.limit !== null
            ? formatTemplate(msg("usage.remainingCount"), {
                remaining: formatCount(w.remaining),
                limit: formatCount(w.limit),
              })
            : formatTemplate(msg("usage.remainingOnly"), { remaining: formatCount(w.remaining) }),
        ),
      );
    }
    if (w.resetsAt) {
      const reset = el("span", "usage-window-reset", resetText(w.resetsAt));
      reset.title = formatDateTime(w.resetsAt);
      foot.push(reset);
    }
    if (foot.length) {
      const f = el("div", "usage-window-foot");
      f.append(...foot);
      row.append(f);
    }
    return row;
  }

  function resetText(iso: string): string {
    const ms = Date.parse(iso) - Date.now();
    if (Number.isNaN(ms)) return "";
    if (ms <= 0) return msg("usage.resetsSoon");
    return formatTemplate(msg("usage.resetsIn"), { time: formatDuration(ms, msg) });
  }

  function balanceBlock(b: AiUsageBalance): HTMLElement | null {
    const lines: HTMLElement[] = [];
    if (b.remaining !== null) {
      const remaining = formatAmount(b.remaining, b.currency);
      const value =
        b.limit !== null
          ? formatTemplate(msg("usage.balanceOf"), { remaining, limit: formatAmount(b.limit, b.currency) })
          : remaining;
      const line = el("div", "usage-balance-line");
      line.append(el("span", "usage-balance-label", msg("usage.balance")), el("span", "usage-balance-value", value));
      lines.push(line);
    }
    const spent: string[] = [];
    const add = (key: Key, n: number | null) => {
      if (n !== null) spent.push(formatTemplate(msg(key), { amount: formatAmount(n, b.currency) }));
    };
    add("usage.spentDaily", b.usedDaily);
    add("usage.spentWeekly", b.usedWeekly);
    add("usage.spentMonthly", b.usedMonthly);
    add("usage.spentTotal", b.used);
    if (spent.length) {
      const line = el("div", "usage-balance-line");
      line.append(el("span", "usage-balance-label", msg("usage.spent")), el("span", "usage-balance-value", spent.join(" · ")));
      lines.push(line);
    }
    const period = b.resetPeriod ? RESET_PERIOD_KEYS[b.resetPeriod.toLowerCase()] : undefined;
    if (period && b.limit !== null) lines.push(el("div", "usage-balance-note", msg(period)));
    if (!lines.length) return null;
    const block = el("div", "usage-balance");
    block.append(...lines);
    return block;
  }

  function card(p: AiProviderUsage): HTMLElement {
    const c = el("div", "usage-card");
    c.setAttribute("role", "listitem");
    c.dataset.harness = p.harness;
    c.dataset.provider = p.providerId;
    c.dataset.status = p.status;

    const head = el("div", "provider-head");
    const info = el("div", "provider-info");
    info.append(el("span", "provider-name", p.name || p.providerId));
    const meta = [p.providerId, msg(KEY_STATUS_KEYS[p.keyStatus] ?? "provider.statusNone")].filter(Boolean).join(" · ");
    const metaEl = el("span", "provider-meta", meta);
    metaEl.title = meta;
    info.append(metaEl);
    head.append(info);
    const badgeText =
      p.status === "unsupported"
        ? msg("usage.statusUnsupported")
        : p.status === "error"
          ? msg("usage.statusError")
          : (p.plan ?? "");
    if (badgeText) {
      const badge = el("span", "usage-badge", badgeText);
      badge.dataset.status = p.status;
      head.append(badge);
    }
    c.append(head);

    const body = el("div", "usage-body");
    if (p.status === "unsupported") {
      body.append(el("div", "usage-note", msg("usage.unsupported")));
    } else if (p.status === "error") {
      // ホストの文言は補足として title に出す（本文はこちらの辞書）
      const note = el("div", "usage-note");
      note.dataset.error = "true";
      setErrorText(note, msg("usage.error"), p.error);
      body.append(note);
    }
    for (const w of p.windows) body.append(windowRow(w));
    const balance = p.balance ? balanceBlock(p.balance) : null;
    if (balance) body.append(balance);
    if (body.childElementCount) c.append(body);
    return c;
  }

  function groups(list: AiProviderUsage[]): Array<[HarnessKind, AiProviderUsage[]]> {
    const order = [...(options.getHarnesses?.() ?? [])];
    for (const p of list) if (!order.includes(p.harness)) order.push(p.harness);
    return order
      .map((h): [HarnessKind, AiProviderUsage[]] => [h, list.filter((p) => p.harness === h)])
      .filter(([, items]) => items.length > 0);
  }

  function renderList(list: AiProviderUsage[]): void {
    if (list.length === 0) {
      listEl.replaceChildren(el("div", "provider-empty", msg("usage.empty")));
      return;
    }
    const grouped = groups(list);
    const showHeadings = grouped.length > 1;
    const out: HTMLElement[] = [];
    for (const [h, items] of grouped) {
      const section = el("section", "usage-group");
      section.dataset.harness = h;
      if (showHeadings) section.append(el("h3", "usage-harness", formatHarnessName(h)));
      const cards = el("div", "usage-cards");
      cards.setAttribute("role", "list");
      cards.append(...items.map(card));
      section.append(cards);
      out.push(section);
    }
    listEl.replaceChildren(...out);
  }

  function render(): void {
    const usable = canUse();
    let status: { text: string; raw: string | null } | null = null;
    if (!usable) status = { text: msg("usage.offline"), raw: null };
    else if (loadError) status = loadError;
    else if (loading && providers === null) status = { text: msg("usage.loading"), raw: null };
    statusEl.hidden = status === null;
    setErrorText(statusTextEl, status?.text ?? "", status?.raw ?? null);
    statusEl.dataset.error = String(Boolean(usable && loadError));

    refreshBtn.hidden = !usable;
    refreshBtn.disabled = loading;
    refreshBtn.textContent = msg(loading ? "usage.refreshing" : "usage.refresh");

    const list = usable && providers ? providers : null;
    const oldest = list ? oldestFetchedAt(list) : null;
    fetchedEl.hidden = oldest === null;
    fetchedEl.textContent = oldest ? formatTemplate(msg("usage.fetchedAt"), { time: formatTime(oldest) }) : "";
    if (list) renderList(list);
    else listEl.replaceChildren();
  }

  refreshBtn.addEventListener("click", () => void load(true), { signal });
  signal.addEventListener("abort", stopTick);

  return {
    show() {
      if (visible) return;
      visible = true;
      startTick();
      void load(false);
    },
    hide() {
      if (!visible) return;
      visible = false;
      stopTick();
    },
    setConnected(next) {
      const was = connected;
      connected = next;
      if (!next) {
        loadSeq++;
        loading = false;
      }
      if (visible && next && !was) void load(false);
      else render();
    },
    applyI18n() {
      setText("usageLabel", msg("usage.title"));
      setText("usageDesc", msg("usage.desc"));
      render();
    },
  };
}

/** 使用率（0〜100）。`usedPercent` が無ければ `remainingPercent`、それも無ければ `limit`・`remaining` から求める */
export function usedPercentOf(w: AiUsageWindow): number | null {
  let p: number | null = null;
  if (w.usedPercent !== null && Number.isFinite(w.usedPercent)) p = w.usedPercent;
  else if (w.remainingPercent !== null && Number.isFinite(w.remainingPercent)) p = 100 - w.remainingPercent;
  else if (w.limit !== null && w.remaining !== null && w.limit > 0) p = ((w.limit - w.remaining) / w.limit) * 100;
  if (p === null) return null;
  return Math.min(100, Math.max(0, p));
}

/** 残り時間（ミリ秒）を「3時間12分」のように短く書く。分は切り上げる */
export function formatDuration(ms: number, msg: (key: Key) => string): string {
  const totalMin = Math.max(1, Math.ceil(ms / 60_000));
  const d = Math.floor(totalMin / 1440);
  const h = Math.floor((totalMin % 1440) / 60);
  const m = totalMin % 60;
  if (d > 0) return formatTemplate(msg("usage.durDays"), { d: String(d), h: String(h) });
  if (h > 0) return formatTemplate(msg("usage.durHours"), { h: String(h), m: String(m) });
  return formatTemplate(msg("usage.durMinutes"), { m: String(m) });
}

function oldestFetchedAt(list: AiProviderUsage[]): string | null {
  let oldest: string | null = null;
  let oldestMs = Infinity;
  for (const p of list) {
    const ms = Date.parse(p.fetchedAt);
    if (Number.isNaN(ms) || ms >= oldestMs) continue;
    oldestMs = ms;
    oldest = p.fetchedAt;
  }
  return oldest;
}
