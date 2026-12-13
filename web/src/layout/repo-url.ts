/** リポジトリの URL の確かめと、URL からの名前の取り出し。 */

export function deriveRepoName(url: string): string {
  const trimmed = url.trim().replace(/\/+$/, "").replace(/\.git$/i, "");
  if (!trimmed) return "";
  const slashIdx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf(":"));
  return slashIdx >= 0 ? trimmed.slice(slashIdx + 1) : trimmed;
}

export function isValidRepoUrl(url: string): boolean {
  const trimmed = url.trim();
  if (!trimmed || /\s/.test(trimmed)) return false;
  const hasScheme = /^(https?|ssh|git|file):\/\/[^\s/]+.*$/i.test(trimmed);
  const isScp = /^[a-zA-Z0-9._-]+@[a-zA-Z0-9._-]+:[^\s]+$/.test(trimmed);
  if (!hasScheme && !isScp) return false;
  return deriveRepoName(trimmed).length > 0;
}
