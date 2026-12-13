/** タイマーの差し替え口（テストで時間を進めるため）。 */
export interface Scheduler {
  setTimeout(fn: () => void, ms: number): unknown;
  clearTimeout(id: unknown): void;
}

export function defaultScheduler(): Scheduler {
  return {
    setTimeout(fn, ms) {
      return globalThis.setTimeout(fn, ms);
    },
    clearTimeout(id) {
      globalThis.clearTimeout(id as ReturnType<typeof setTimeout>);
    },
  };
}
