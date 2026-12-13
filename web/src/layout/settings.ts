import { type Lang, UI_STORAGE_KEY } from "../core";
import type { UiSettings } from "./types";

/** 画面の設定（言語・文字の大きさ・テーマ・送信キー・ペインの幅と開閉）を localStorage に保存する。 */

export const CLOSE_GAP = 60;
export const MAIN_MIN = 360;
export const DEFAULT_SIDEBAR_W = 264;
export const DEFAULT_FILES_W = 400;

const DEFAULT_SETTINGS: UiSettings = {
  lang: "ja",
  fontSize: "medium",
  theme: "system",
  sendKey: "enter",
  sidebarWidth: DEFAULT_SIDEBAR_W,
  filePaneWidth: DEFAULT_FILES_W,
  sidebarCollapsed: false,
  filesOpen: false,
};

export function loadSettings(): UiSettings {
  try {
    const raw = localStorage.getItem(UI_STORAGE_KEY);
    if (!raw) return { ...DEFAULT_SETTINGS };
    const parsed = JSON.parse(raw) as Partial<UiSettings> & { language?: unknown };
    const savedLang: Lang =
      parsed.lang === "en" || parsed.lang === "ja"
        ? parsed.lang
        : parsed.language === "en" || parsed.language === "ja"
          ? parsed.language
          : "ja";
    return {
      lang: savedLang,
      fontSize:
        parsed.fontSize === "small" || parsed.fontSize === "large" || parsed.fontSize === "medium"
          ? parsed.fontSize
          : "medium",
      theme:
        parsed.theme === "light" || parsed.theme === "dark" || parsed.theme === "system"
          ? parsed.theme
          : "system",
      sendKey:
        parsed.sendKey === "ctrl-enter" || parsed.sendKey === "shift-enter" || parsed.sendKey === "enter"
          ? parsed.sendKey
          : "enter",
      sidebarWidth:
        typeof parsed.sidebarWidth === "number" && Number.isFinite(parsed.sidebarWidth)
          ? parsed.sidebarWidth
          : DEFAULT_SIDEBAR_W,
      filePaneWidth:
        typeof parsed.filePaneWidth === "number" && Number.isFinite(parsed.filePaneWidth)
          ? parsed.filePaneWidth
          : DEFAULT_FILES_W,
      sidebarCollapsed: Boolean(parsed.sidebarCollapsed),
      filesOpen: Boolean(parsed.filesOpen),
    };
  } catch {
    return { ...DEFAULT_SETTINGS };
  }
}

export function saveSettings(settings: UiSettings): void {
  try {
    localStorage.setItem(UI_STORAGE_KEY, JSON.stringify(settings));
  } catch {
    // ストレージ制限時は無視
  }
}
