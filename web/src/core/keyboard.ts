/** タッチ主体の端末（スマホ・タブレット）か。物理キーボードがない前提で Enter は改行にし、送信はボタンに任せる */
function isTouchPrimary(): boolean {
  return typeof matchMedia === "function" && matchMedia("(pointer: coarse) and (hover: none)").matches;
}

/** 既定の送信キー：修飾キーなしの Enter。IME の変換中は送らない。タッチ主体の端末では Enter は改行（送信はボタン）。 */
export function defaultShouldSend(e: KeyboardEvent): boolean {
  if (e.isComposing || e.keyCode === 229) return false;
  if (isTouchPrimary()) return false;
  return e.key === "Enter" && !e.shiftKey && !e.ctrlKey && !e.metaKey && !e.altKey;
}
