/** リポジトリの URL の確かめと、URL からの名前の取り出し。 */

export function deriveRepoName(url: string): string {
  const trimmed = url.trim().replace(/\/+$/, "").replace(/\.git$/i, "");
  if (!trimmed) return "";
  const slashIdx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf(":"));
  return slashIdx >= 0 ? trimmed.slice(slashIdx + 1) : trimmed;
}

/**
 * 登録できる URL か。ホスト（host/internal/gitops の validateRepoURL）と同じく
 * `https://`・`ssh://`・`user@host:path`（scp 形式）だけを通す（docs/design/01_requirements.md「リポジトリ登録・削除」）。
 * `http://`・`git://`・`file://`・ローカルパス・`ext::` などは送る前に断る。
 */
export function isValidRepoUrl(url: string): boolean {
  const trimmed = url.trim();
  if (!trimmed || /\s/.test(trimmed) || trimmed.startsWith("-") || trimmed.includes("::")) return false;
  const scheme = /^(https|ssh):\/\/([^/?#]*)/i.exec(trimmed);
  let ok: boolean;
  if (scheme) {
    ok = scheme[2] !== "" && !scheme[2].startsWith("-");
  } else if (trimmed.includes("://")) {
    ok = false;
  } else {
    ok = /^[^@/:]+@[^@/:-][^@/:]*:.+$/.test(trimmed);
  }
  return ok && deriveRepoName(trimmed).length > 0;
}
