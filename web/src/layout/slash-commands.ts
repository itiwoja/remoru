import { formatTemplate, TOKEN_STORAGE_KEY, type Lang, type Key } from "../core";
import { saveSettings } from "./settings";
import type { FontSize, SendKey, ThemeMode, UiSettings } from "./types";

/**
 * 入力欄のスラッシュコマンドで画面設定を変える（旧・SCR-014 設定モーダルの後継）。
 *
 * `/` で始まる入力は AI へ送らず、ここで処理して結果の文言を返す。
 * 接続中かどうか・セッションがあるかには依らない（すべてブラウザ内の設定）。
 */

export interface SlashCommandDeps {
  settings: UiSettings;
  msg: (key: Key) => string;
  /** 言語変更後に画面全体を描き直す */
  applyAllI18n: () => void;
  applyFontSize: () => void;
  applyTheme: () => void;
  onLangChange?: (lang: Lang) => void;
  onForgetToken?: () => void;
}

const LANGS: ReadonlyArray<Lang> = ["ja", "en"];
const FONT_SIZES: ReadonlyArray<FontSize> = ["small", "medium", "large"];
const THEMES: ReadonlyArray<ThemeMode> = ["light", "dark", "system"];
const SEND_KEYS: ReadonlyArray<SendKey> = ["enter", "ctrl-enter", "shift-enter"];

function currentSettingsText(deps: SlashCommandDeps): string {
  const { settings, msg } = deps;
  return [
    `${msg("settings.language")}: ${settings.lang}`,
    `${msg("settings.fontSize")}: ${settings.fontSize}`,
    `${msg("settings.theme")}: ${settings.theme}`,
    `${msg("settings.sendKey")}: ${settings.sendKey}`,
  ].join("\n");
}

/** `/` 始まりなら処理して案内文を返し、そうでなければ null（通常送信） */
export function handleSlashCommand(text: string, deps: SlashCommandDeps): string | null {
  const trimmed = text.trim();
  if (!trimmed.startsWith("/")) return null;

  const { settings, msg } = deps;
  const [rawName, ...rest] = trimmed.split(/\s+/);
  const name = (rawName ?? "").toLowerCase();
  const arg = (rest[0] ?? "").toLowerCase();

  function pick<T extends string>(
    allowed: ReadonlyArray<T>,
    current: T,
  ): { value: T } | { message: string } {
    if (!arg) return { message: `${current}\n${allowed.join("|")}` };
    return (allowed as ReadonlyArray<string>).includes(arg)
      ? { value: arg as T }
      : { message: formatTemplate(msg("slash.invalid"), { value: arg, choices: allowed.join("|") }) };
  }

  switch (name) {
    case "/help":
      return msg("slash.help");
    case "/settings":
      return `${currentSettingsText(deps)}\n${msg("slash.help")}`;
    case "/lang": {
      const picked = pick(LANGS, settings.lang);
      if (!("value" in picked)) return picked.message;
      const changed = settings.lang !== picked.value;
      settings.lang = picked.value;
      saveSettings(settings);
      deps.applyAllI18n();
      if (changed) deps.onLangChange?.(settings.lang);
      return currentSettingsText(deps);
    }
    case "/font": {
      const picked = pick(FONT_SIZES, settings.fontSize);
      if (!("value" in picked)) return picked.message;
      settings.fontSize = picked.value;
      saveSettings(settings);
      deps.applyFontSize();
      return currentSettingsText(deps);
    }
    case "/theme": {
      const picked = pick(THEMES, settings.theme);
      if (!("value" in picked)) return picked.message;
      settings.theme = picked.value;
      saveSettings(settings);
      deps.applyTheme();
      return currentSettingsText(deps);
    }
    case "/send": {
      const picked = pick(SEND_KEYS, settings.sendKey);
      if (!("value" in picked)) return picked.message;
      settings.sendKey = picked.value;
      saveSettings(settings);
      return currentSettingsText(deps);
    }
    case "/forget-token": {
      try {
        localStorage.removeItem(TOKEN_STORAGE_KEY);
        sessionStorage.removeItem(TOKEN_STORAGE_KEY);
      } catch {
        // ignore
      }
      deps.onForgetToken?.();
      return msg("slash.forgotToken");
    }
    default:
      return formatTemplate(msg("slash.unknown"), { command: name });
  }
}
