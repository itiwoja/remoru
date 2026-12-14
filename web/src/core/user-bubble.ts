// 自分の発言の吹き出し。ホストが本文の後ろに足した画像の行（01「チャット（AI）」）を札にして出す。

/** 履歴の本文の後ろにホストが足す行の頭（ホストの attach.LinePrefix と同じ） */
const LINE_PREFIX = "[Attached image: ";

/** 履歴の自分の発言を、本文と添えた画像のパスに分ける */
export function splitAttachedImages(content: string): { text: string; paths: string[] } {
  const lines = content.split("\n");
  const paths: string[] = [];
  while (lines.length > 0) {
    const last = lines[lines.length - 1] ?? "";
    if (!last.startsWith(LINE_PREFIX) || !last.endsWith("]")) break;
    paths.unshift(last.slice(LINE_PREFIX.length, -1));
    lines.pop();
  }
  if (paths.length === 0) return { text: content, paths };
  return { text: lines.join("\n").replace(/\n+$/, ""), paths };
}

/**
 * 自分の発言の吹き出しの中身を作る。画像の行は本文から外して札にする。
 * 元の本文（コピー・編集・再送信で使う）は wrap の data-content に残す。
 */
export function fillUserBubble(
  wrap: HTMLElement,
  bubble: HTMLElement,
  content: string,
  imageLabel: (n: number) => string,
  imageCount?: number,
): void {
  const { text, paths } = splitAttachedImages(content);
  const count = imageCount ?? paths.length;
  if (count === 0) {
    bubble.textContent = content;
    delete wrap.dataset.content;
    return;
  }
  wrap.dataset.content = content;
  bubble.replaceChildren();
  if (text) {
    const textEl = document.createElement("span");
    textEl.className = "msg-user-text";
    textEl.textContent = text;
    bubble.appendChild(textEl);
  }
  const list = document.createElement("span");
  list.className = "msg-user-images";
  for (let i = 0; i < count; i++) {
    const chip = document.createElement("span");
    chip.className = "msg-user-image";
    chip.textContent = imageLabel(i + 1);
    const path = paths[i];
    if (path) chip.title = path;
    list.appendChild(chip);
  }
  bubble.appendChild(list);
}

/** 自分の発言の元の本文（画像の行を含む） */
export function userContentOf(wrap: HTMLElement): string {
  return wrap.dataset.content ?? wrap.querySelector<HTMLElement>(".msg-user")?.textContent ?? "";
}
