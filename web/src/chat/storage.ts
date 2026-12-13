import type { HarnessKind } from "../protocol.gen";

/**
 * チャットがブラウザに残すもの：セッションごとのハーネス・モデル・推論の強さの選択（remoru.chat）と、
 * セッションの最初の送信がまだか（remoru.chat.fresh）。
 */

export interface SavedChatSelection {
  harness: HarnessKind;
  model: string;
  effort: string | null;
}

const STORAGE_KEY = "remoru.chat";

const FRESH_KEY = "remoru.chat.fresh";

export function readFreshMap(): Map<string, boolean> {
  const map = new Map<string, boolean>();
  try {
    const raw = JSON.parse(localStorage.getItem(FRESH_KEY) ?? "{}") as unknown;
    if (raw && typeof raw === "object") {
      for (const [k, v] of Object.entries(raw)) if (typeof v === "boolean") map.set(k, v);
    }
  } catch {
    // 壊れた値は無視
  }
  return map;
}

export function writeFreshMap(map: Map<string, boolean>): void {
  try {
    localStorage.setItem(FRESH_KEY, JSON.stringify(Object.fromEntries(map)));
  } catch {
    // 保存できなくても動作は続ける
  }
}

export function isHarnessKind(value: unknown): value is HarnessKind {
  return value === "pi" || value === "opencode" || value === "claude-code";
}

export function readSavedSelections(): Record<string, SavedChatSelection> {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return {};
    }
    const out: Record<string, SavedChatSelection> = {};
    for (const [sid, val] of Object.entries(parsed as Record<string, unknown>)) {
      if (!val || typeof val !== "object" || Array.isArray(val)) continue;
      const rec = val as Record<string, unknown>;
      if (!isHarnessKind(rec.harness) || typeof rec.model !== "string") continue;
      const effort =
        rec.effort === null || typeof rec.effort === "string" ? rec.effort : null;
      out[sid] = {
        harness: rec.harness,
        model: rec.model,
        effort,
      };
    }
    return out;
  } catch {
    return {};
  }
}

export function writeSavedSelection(sessionId: string, sel: SavedChatSelection): void {
  try {
    const all = readSavedSelections();
    all[sessionId] = sel;
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(all));
  } catch {
    // ストレージ制限時は無視
  }
}
