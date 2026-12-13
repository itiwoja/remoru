import { formatTemplate, TOKEN_STORAGE_KEY, type Lang, type Key } from "../core";
import { saveSettings } from "./settings";
import type { AiCommand } from "../protocol.gen";
import type { FontSize, ThemeMode, UiSettings } from "./types";

/**
 * 入力欄のスラッシュコマンドで画面設定を変える（旧・SCR-014 設定モーダルの後継）。
 *
 * `/` で始まる入力は AI へ送らず、ここで処理して結果の文言を返す。
 * 接続中かどうか・セッションがあるかには依らない（すべてブラウザ内の設定）。
 * 入力中は `listSlashSuggestions` が使えるコマンド（引数まで）を候補として返す。
 */

export interface SlashCommandDeps {
  settings: UiSettings;
  /** ハーネス側のコマンド。名前が一致したらローカル処理せず AI へ送る */
  harnessCommands?: ReadonlyArray<AiCommand>;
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

/** 入力欄に出す補完候補（chat 側の候補表示と同形） */
export interface SlashSuggestionItem {
  /** 選んだときに入力全体を置き換える文字列 */
  insertText: string;
  label: string;
  detail: string;
}

interface SlashCommandDef {
  name: string;
  descriptionKey: Key;
  choices?: ReadonlyArray<string>;
  current?: (settings: UiSettings) => string;
}

/** 使えるコマンドの正本。実行側の分岐と候補表示で共有する */
export const SLASH_COMMANDS: ReadonlyArray<SlashCommandDef> = [
  { name: "/help", descriptionKey: "slash.desc.help" },
  { name: "/lang", descriptionKey: "slash.desc.lang", choices: LANGS, current: (s) => s.lang },
  { name: "/font", descriptionKey: "slash.desc.font", choices: FONT_SIZES, current: (s) => s.fontSize },
  { name: "/theme", descriptionKey: "slash.desc.theme", choices: THEMES, current: (s) => s.theme },
  { name: "/forget-token", descriptionKey: "slash.desc.forgetToken" },
];

/**
 * 入力中のスラッシュコマンドの候補を返す。
 * コマンド名の途中ならコマンド名を、引数が必要なコマンドの後は引数の候補を出す。
 */
export function listSlashSuggestions(
  text: string,
  deps: { settings: UiSettings; msg: (key: Key) => string; harnessCommands?: ReadonlyArray<AiCommand> },
): SlashSuggestionItem[] {
  const trimmed = text.trimStart();
  if (!trimmed.startsWith("/")) return [];
  const { settings, msg } = deps;

  const spaceAt = trimmed.search(/\s/);
  if (spaceAt === -1) {
    const prefix = trimmed.toLowerCase();
    const local = SLASH_COMMANDS.filter((def) => def.name.startsWith(prefix)).map((def) => ({
      insertText: def.choices ? `${def.name} ` : def.name,
      label: def.choices ? `${def.name} ${def.choices.join("|")}` : def.name,
      detail: msg(def.descriptionKey),
    }));
    // ハーネス側のコマンド（拡張・プロンプトテンプレート・スキル）も候補に出す。
    // ローカルコマンドと名前が重なったらローカルを優先する。
    const localNames = new Set(SLASH_COMMANDS.map((d) => d.name));
    const harness = (deps.harnessCommands ?? [])
      .filter((c) => {
        const n = `/${c.name}`.toLowerCase();
        return n.startsWith(prefix) && !localNames.has(n);
      })
      .map((c) => ({
        insertText: `/${c.name} `,
        label: `/${c.name}`,
        detail: c.description ?? "",
      }));
    return [...local, ...harness];
  }

  const def = SLASH_COMMANDS.find((d) => d.name === trimmed.slice(0, spaceAt).toLowerCase());
  if (!def?.choices) return [];
  const rest = trimmed.slice(spaceAt).trim();
  if (/\s/.test(rest)) return [];
  const argPrefix = rest.toLowerCase();
  const current = def.current?.(settings);
  return def.choices
    .filter((choice) => choice.startsWith(argPrefix))
    .map((choice) => ({
      insertText: `${def.name} ${choice}`,
      label: `${def.name} ${choice}`,
      detail: choice === current ? msg("slash.current") : msg(def.descriptionKey),
    }));
}

function currentSettingsText(deps: SlashCommandDeps): string {
  const { settings, msg } = deps;
  return [
    `${msg("settings.language")}: ${settings.lang}`,
    `${msg("settings.fontSize")}: ${settings.fontSize}`,
    `${msg("settings.theme")}: ${settings.theme}`,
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
    default: {
      // ハーネス側のコマンドは AI へそのまま送る（null = 通常送信）
      const isHarness = (deps.harnessCommands ?? []).some((c) => `/${c.name}`.toLowerCase() === name);
      if (isHarness) return null;
      return formatTemplate(msg("slash.unknown"), { command: name });
    }
  }
}
