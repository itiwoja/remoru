/** ファイルのパスと中身の小さな判定。 */

/** これより大きいファイルはエディタで開かない */
export const MAX_FILE_BYTES = 2 * 1024 * 1024;

export function parentDirOf(path: string): string {
  const idx = path.lastIndexOf("/");
  return idx < 0 ? "" : path.slice(0, idx);
}

export function ancestorDirsOf(path: string): string[] {
  const parts = path.split("/");
  const out: string[] = [""];
  for (let i = 0; i < parts.length - 1; i += 1) {
    out.push(parts.slice(0, i + 1).join("/"));
  }
  return out;
}

export function isBinaryOrTooLarge(content: string): boolean {
  if (content.includes("\0")) return true;
  if (content.length * 4 > MAX_FILE_BYTES) {
    return new TextEncoder().encode(content).byteLength > MAX_FILE_BYTES;
  }
  return false;
}
