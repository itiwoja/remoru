/** エディタの Tab / Shift+Tab：選んだ行をまとめて字下げ・字上げする。 */

export interface TabIndentResult {
  value: string;
  selectionStart: number;
  selectionEnd: number;
}

export function applyTabIndent(
  value: string,
  start: number,
  end: number,
  shift: boolean,
): TabIndentResult {
  const s = Math.max(0, Math.min(start, value.length));
  const e = Math.max(s, Math.min(end, value.length));
  const selected = value.slice(s, e);

  if (!shift && !selected.includes("\n")) {
    const next = value.slice(0, s) + "  " + value.slice(e);
    return {
      value: next,
      selectionStart: s + 2,
      selectionEnd: s + 2,
    };
  }

  const lineStart = s === 0 ? 0 : value.lastIndexOf("\n", s - 1) + 1;
  const effectiveEnd = e > s && value[e - 1] === "\n" ? e - 1 : e;
  const nextNl = value.indexOf("\n", effectiveEnd);
  const lineEnd = nextNl === -1 ? value.length : nextNl;
  const block = value.slice(lineStart, lineEnd);
  const lines = block.split("\n");

  if (!shift) {
    const indented = lines.map((line) => `  ${line}`).join("\n");
    const next = value.slice(0, lineStart) + indented + value.slice(lineEnd);
    return {
      value: next,
      selectionStart: s + 2,
      selectionEnd: e + 2 * lines.length,
    };
  }

  let firstRemoved = 0;
  let totalRemoved = 0;
  const outdentLines = lines.map((line, idx) => {
    let remove = 0;
    if (line.startsWith("  ")) {
      remove = 2;
    } else if (line.startsWith(" ") || line.startsWith("\t")) {
      remove = 1;
    }
    if (idx === 0) firstRemoved = remove;
    totalRemoved += remove;
    return line.slice(remove);
  });

  if (totalRemoved === 0) {
    return { value, selectionStart: s, selectionEnd: e };
  }

  const next = value.slice(0, lineStart) + outdentLines.join("\n") + value.slice(lineEnd);
  const colInFirst = s - lineStart;
  const nextStart = s - Math.min(firstRemoved, colInFirst);
  const nextEnd = Math.max(nextStart, e - totalRemoved);
  return {
    value: next,
    selectionStart: nextStart,
    selectionEnd: nextEnd,
  };
}
