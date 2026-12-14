import type { ConnStore } from "../core";

/**
 * ホストを更新したら、開いている画面を新しい Web に読み直す。
 * 設計：docs/design/03_architecture.md「Web」の「ホストの更新」
 *
 * ホストが入れ替わるとソケットが切れてつなぎ直すので、つなぎ直したときに `/`（index.html、no-cache）を
 * 取り直し、入口のスクリプト（Vite がハッシュを付ける）が今の画面と違えば読み直す。
 * 送っていない入力・保存していないファイルがあるあいだは待ち、無くなったら読み直す。
 */

/** 読み直してよいかを確かめ直す間隔 */
export const WEB_UPDATE_RETRY_MS = 5_000;

export interface WebUpdateOptions {
  store: ConnStore;
  /** 今の画面の document */
  doc: Document;
  /** `/` の HTML を取り直す */
  fetchIndex: () => Promise<string>;
  /** 読み直しても失うものが無いか */
  canReload: () => boolean;
  reload: () => void;
  setInterval?: (fn: () => void, ms: number) => unknown;
  clearInterval?: (handle: unknown) => void;
}

/** document の入口のスクリプトのパス（`/assets/index-xxxx.js`）。無ければ null */
export function entryScriptPath(doc: Document): string | null {
  const src = doc.querySelector('script[type="module"][src]')?.getAttribute("src");
  if (!src) return null;
  try {
    return new URL(src, "http://x/").pathname;
  } catch {
    return null;
  }
}

/** `/` の HTML の入口のスクリプトのパス。読めなければ null */
export function entryScriptPathOfHtml(html: string): string | null {
  return entryScriptPath(new DOMParser().parseFromString(html, "text/html"));
}

export function fetchIndexHtml(): Promise<string> {
  return fetch("/", { cache: "no-store", credentials: "same-origin" }).then((res) => {
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return res.text();
  });
}

/** つなぎ直すたびに新しい Web が出ていないかを見る。戻り値で見るのをやめる */
export function watchWebUpdate(opts: WebUpdateOptions): () => void {
  const setTimer = opts.setInterval ?? ((fn, ms) => window.setInterval(fn, ms));
  const clearTimer = opts.clearInterval ?? ((h) => window.clearInterval(h as number));
  const current = entryScriptPath(opts.doc);
  let wasConnected = opts.store.getState().phase === "connected";
  let seenConnected = wasConnected;
  let checking = false;
  let waitTimer: unknown = null;
  let stopped = false;

  const tryReload = (): boolean => {
    if (stopped || !opts.canReload()) return false;
    stop();
    opts.reload();
    return true;
  };

  const waitAndReload = () => {
    if (tryReload() || waitTimer !== null) return;
    waitTimer = setTimer(() => {
      tryReload();
    }, WEB_UPDATE_RETRY_MS);
  };

  const check = async () => {
    // 開発のサーバー（vite）など、入口が分からない画面では何もしない
    if (current === null || checking || waitTimer !== null) return;
    checking = true;
    try {
      const next = entryScriptPathOfHtml(await opts.fetchIndex());
      if (next !== null && next !== current) waitAndReload();
    } catch {
      // 取れなければ次につなぎ直したときにまた見る
    } finally {
      checking = false;
    }
  };

  const unsubscribe = opts.store.subscribe((state) => {
    const connected = state.phase === "connected";
    if (connected && !wasConnected) {
      if (seenConnected) void check();
      seenConnected = true;
    }
    wasConnected = connected;
  });

  function stop(): void {
    stopped = true;
    unsubscribe();
    if (waitTimer !== null) clearTimer(waitTimer);
    waitTimer = null;
  }

  return stop;
}
