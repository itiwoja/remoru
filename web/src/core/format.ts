import type { HarnessKind } from "../protocol.gen";

/** 辞書の文言の `{name}` を値で置き換える（各名前の最初の 1 か所）。 */
export function formatTemplate(template: string, vars: Record<string, string>): string {
  let out = template;
  for (const [k, v] of Object.entries(vars)) {
    out = out.replace(`{${k}}`, v);
  }
  return out;
}

/** ハーネスの表示名。 */
export function formatHarnessName(harness: HarnessKind): string {
  if (harness === "pi") return "Pi";
  if (harness === "claude-code") return "Claude Code";
  if (harness === "antigravity") return "Antigravity";
  return harness;
}
