import { formatTemplate, type Key } from "../core";
import type { AiCommand } from "../protocol.gen";

/**
 * 入力欄の `/` コマンド。
 *
 * ローカルコマンドの `/new`・`/resume` と、ハーネス側で使えるコマンド
 * （拡張・プロンプトテンプレート・スキル）を出す。ハーネス側のものはそのまま AI へ送る。
 */

export interface SlashCommandDeps {
  msg: (key: Key) => string;
  /** ハーネス側のコマンド。名前が一致したらローカル処理せず AI へ送る */
  harnessCommands?: ReadonlyArray<AiCommand>;
}

/** 入力欄に出す補完候補（chat 側の候補表示と同形） */
export interface SlashSuggestionItem {
  /** 選んだときに入力全体を置き換える文字列 */
  insertText: string;
  label: string;
  detail: string;
}

/**
 * 入力中のスラッシュコマンドの候補を返す。
 * コマンド名の途中なら候補を出し、空白のあとは出さない（引数はそのまま打つ）。
 */
export function listSlashSuggestions(
  text: string,
  deps: { harnessCommands?: ReadonlyArray<AiCommand>; msg?: (key: Key) => string },
): SlashSuggestionItem[] {
  const trimmed = text.trimStart();
  if (!trimmed.startsWith("/")) return [];
  if (/\s/.test(trimmed)) return [];

  const prefix = trimmed.toLowerCase();
  const local = ["new", "resume"]
    .filter((name) => `/${name}`.startsWith(prefix))
    .map((name) => ({
      insertText: `/${name}`,
      label: `/${name}`,
      detail: deps.msg?.(name === "new" ? "slash.newDescription" : "slash.resumeDescription") ?? "",
    }));
  const harness = (deps.harnessCommands ?? [])
    .filter((c) => `/${c.name}`.toLowerCase().startsWith(prefix))
    .map((c) => ({
      insertText: `/${c.name} `,
      label: `/${c.name}`,
      detail: c.description ?? "",
    }));
  return [...local, ...harness];
}

/** `/` 始まりなら処理して案内文を返し、ハーネス側コマンドと通常入力は null（通常送信） */
export function handleSlashCommand(text: string, deps: SlashCommandDeps): string | null {
  const trimmed = text.trim();
  if (!trimmed.startsWith("/")) return null;

  const [rawName] = trimmed.split(/\s+/);
  const name = (rawName ?? "").toLowerCase();
  const isHarness = (deps.harnessCommands ?? []).some((c) => `/${c.name}`.toLowerCase() === name);
  if (name === "/new" || name === "/resume" || isHarness) return null;
  return formatTemplate(deps.msg("slash.unknown"), { command: name });
}
