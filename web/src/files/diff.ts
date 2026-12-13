/** 保存前に見せる行の差分（追加・削除の行数と、追加された行の番号）。 */

const MAX_LCS_CELLS = 250_000;

export interface LineDiffResult {
  added: Set<number>;
  add: number;
  del: number;
}

function toDiffLines(text: string): string[] {
  if (text.length === 0) return [];
  return text.replace(/\n$/, "").split("\n");
}

export function lineDiff(before: string, after: string): LineDiffResult {
  if (before === after) {
    return { added: new Set(), add: 0, del: 0 };
  }
  const aLines = toDiffLines(before);
  const bLines = toDiffLines(after);
  const n = aLines.length;
  const m = bLines.length;

  let prefix = 0;
  while (prefix < n && prefix < m && aLines[prefix] === bLines[prefix]) {
    prefix += 1;
  }

  let suffix = 0;
  while (
    suffix < n - prefix &&
    suffix < m - prefix &&
    aLines[n - 1 - suffix] === bLines[m - 1 - suffix]
  ) {
    suffix += 1;
  }

  const midA = aLines.slice(prefix, n - suffix);
  const midB = bLines.slice(prefix, m - suffix);
  const midN = midA.length;
  const midM = midB.length;
  const added = new Set<number>();

  if (midN === 0) {
    for (let j = 0; j < midM; j += 1) {
      added.add(prefix + j + 1);
    }
    return { added, add: added.size, del: 0 };
  }
  if (midM === 0) {
    return { added, add: 0, del: midN };
  }

  if (midN * midM <= MAX_LCS_CELLS) {
    const dp: Uint32Array[] = Array.from({ length: midN + 1 }, () => new Uint32Array(midM + 1));
    for (let i = midN - 1; i >= 0; i -= 1) {
      for (let j = midM - 1; j >= 0; j -= 1) {
        dp[i][j] =
          midA[i] === midB[j]
            ? dp[i + 1][j + 1] + 1
            : Math.max(dp[i + 1][j], dp[i][j + 1]);
      }
    }
    let i = 0;
    let j = 0;
    let del = 0;
    while (i < midN && j < midM) {
      if (midA[i] === midB[j]) {
        i += 1;
        j += 1;
      } else if (dp[i + 1][j] >= dp[i][j + 1]) {
        del += 1;
        i += 1;
      } else {
        added.add(prefix + j + 1);
        j += 1;
      }
    }
    del += midN - i;
    while (j < midM) {
      added.add(prefix + j + 1);
      j += 1;
    }
    return { added, add: added.size, del };
  }

  // 大規模ファイル向けフォールバック：マルチセット比較で高速に概算する
  const counts = new Map<string, number>();
  for (const line of midA) {
    counts.set(line, (counts.get(line) ?? 0) + 1);
  }
  let matched = 0;
  for (let j = 0; j < midM; j += 1) {
    const c = counts.get(midB[j]) ?? 0;
    if (c > 0) {
      counts.set(midB[j], c - 1);
      matched += 1;
    } else {
      added.add(prefix + j + 1);
    }
  }
  return { added, add: added.size, del: midN - matched };
}
