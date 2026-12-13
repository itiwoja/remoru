import type { ChatDone } from "../protocol.gen";

/**
 * AI の実行が終わったときの通知。自分で送った実行だけを、画面を見ていないときに 1 回だけ知らせる。
 * 平文 HTTP では Notification が使えないので何もしない。
 */

export interface RunNotifier {
  /** 自分が送った実行を通知の対象にする */
  track(runId: string): void;
  untrack(runId: string): void;
  /** 対象のうち、`keep` に入っていないものを外す（再同期で終わっていた実行） */
  retainOnly(keep: ReadonlySet<string>): void;
  /** 送信のときに、まだ聞いていなければ通知の許可を求める */
  requestPermissionIfNeeded(): void;
  /** `chat.done` を受けたとき（対象から外す前に呼ぶ） */
  notifyDone(done: ChatDone): void;
}

export interface RunNotifierOptions {
  isPlainHttp: () => boolean;
  isInactive: () => boolean;
  title: () => string;
  /** `{thread}` を含む本文の雛形 */
  bodyTemplate: () => string;
  getThreadLabel?: (sessionId?: string) => string;
  onClick: (sessionId: string) => void;
  /** 差し替え（テスト・exe 用）。あればブラウザの Notification は使わない */
  notify?: (title: string, body: string, onClick: () => void) => void;
}

export function createRunNotifier(options: RunNotifierOptions): RunNotifier {
  const notifiable = new Set<string>();
  const notified = new Set<string>();
  let permissionRequested = false;

  return {
    track(runId) {
      notifiable.add(runId);
    },
    untrack(runId) {
      notifiable.delete(runId);
    },
    retainOnly(keep) {
      for (const runId of Array.from(notifiable)) {
        if (!keep.has(runId)) notifiable.delete(runId);
      }
    },
    requestPermissionIfNeeded() {
      if (options.isPlainHttp()) return;
      if (options.notify) return;
      if (permissionRequested) return;
      if (typeof Notification === "undefined") return;
      if (Notification.permission !== "default") return;
      permissionRequested = true;
      try {
        void Promise.resolve(Notification.requestPermission()).catch(() => {});
      } catch {
        // 非対応環境は無視
      }
    },
    notifyDone(done) {
      if (done.status !== "completed" && done.status !== "failed") return;
      if (options.isPlainHttp()) return;
      if (!notifiable.has(done.runId)) return;
      if (notified.has(done.runId)) return;
      if (!options.isInactive()) return;

      notified.add(done.runId);
      const title = options.title();
      const threadLabel = options.getThreadLabel?.(done.sessionId) || done.sessionId;
      const body = options.bodyTemplate().replace("{thread}", threadLabel);
      const onClick = () => {
        if (typeof window !== "undefined" && typeof window.focus === "function") {
          window.focus();
        }
        options.onClick(done.sessionId);
      };

      if (options.notify) {
        options.notify(title, body, onClick);
        return;
      }

      if (typeof Notification === "undefined") return;

      const showNative = () => {
        try {
          const n = new Notification(title, { body });
          n.onclick = () => {
            onClick();
            n.close?.();
          };
        } catch {
          // 通知作成失敗時は無視
        }
      };

      if (Notification.permission === "granted") {
        showNative();
      } else if (Notification.permission === "default" && !permissionRequested) {
        permissionRequested = true;
        void Promise.resolve(Notification.requestPermission())
          .then((perm) => {
            if (perm === "granted") showNative();
          })
          .catch(() => {});
      }
    },
  };
}
