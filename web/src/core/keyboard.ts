/** 既定の送信キー：修飾キーなしの Enter。IME の変換中は送らない。 */
export function defaultShouldSend(e: KeyboardEvent): boolean {
  if (e.isComposing || e.keyCode === 229) return false;
  return e.key === "Enter" && !e.shiftKey && !e.ctrlKey && !e.metaKey && !e.altKey;
}
