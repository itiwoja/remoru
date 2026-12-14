/**
 * いま AI の実行が動いている session の集合。チャット（chat-ui）が更新し、
 * サイドバーの worktree タブが動いているものを明るく・止まっているものを薄く描くのに使う。
 */

let running: ReadonlySet<string> = new Set();
const listeners = new Set<(running: ReadonlySet<string>) => void>();

/** 実行中の session 集合を置き換える。変わったときだけ通知する */
export function setRunningSessions(next: ReadonlySet<string>): void {
  if (next.size === running.size && [...next].every((id) => running.has(id))) return;
  running = new Set(next);
  for (const fn of listeners) fn(running);
}

export function isSessionRunning(sessionId: string | null | undefined): boolean {
  return sessionId != null && running.has(sessionId);
}

/** 実行中の集合が変わったときに呼ばれる。戻り値で購読を解除する */
export function onRunningSessionsChange(fn: (running: ReadonlySet<string>) => void): () => void {
  listeners.add(fn);
  return () => {
    listeners.delete(fn);
  };
}
