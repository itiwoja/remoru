import { describe, expect, it, vi } from "vitest";
import { createConnStore } from "../src/core";
import { entryScriptPathOfHtml, watchWebUpdate, WEB_UPDATE_RETRY_MS } from "../src/conn";

const html = (entry: string) =>
  `<!doctype html><html><head><script type="module" crossorigin src="${entry}"></script></head><body></body></html>`;

function docWith(entry: string | null): Document {
  return new DOMParser().parseFromString(entry ? html(entry) : "<html></html>", "text/html");
}

function setup(opts: { current?: string | null; next?: string; canReload?: () => boolean } = {}) {
  const store = createConnStore();
  const reload = vi.fn();
  const fetchIndex = vi.fn(async () => html(opts.next ?? "/assets/index-new.js"));
  const timers: Array<() => void> = [];
  const stop = watchWebUpdate({
    store,
    doc: docWith(opts.current === undefined ? "/assets/index-old.js" : opts.current),
    fetchIndex,
    canReload: opts.canReload ?? (() => true),
    reload,
    setInterval: (fn, ms) => {
      expect(ms).toBe(WEB_UPDATE_RETRY_MS);
      timers.push(fn);
      return timers.length;
    },
    clearInterval: () => {
      timers.length = 0;
    },
  });
  const reconnect = async () => {
    store.update({ phase: "connected" });
    store.update({ phase: "disconnected" });
    store.update({ phase: "connected" });
    await vi.waitFor(() => expect(fetchIndex).toHaveBeenCalled());
    await Promise.resolve();
  };
  return { store, reload, fetchIndex, timers, stop, reconnect };
}

describe("entryScriptPathOfHtml", () => {
  it("入口のスクリプトのパスを返す", () => {
    expect(entryScriptPathOfHtml(html("/assets/index-abc.js"))).toBe("/assets/index-abc.js");
    expect(entryScriptPathOfHtml("<html></html>")).toBeNull();
  });
});

describe("watchWebUpdate", () => {
  it("最初の接続では見ない", async () => {
    const { store, fetchIndex } = setup();
    store.update({ phase: "connected" });
    await Promise.resolve();
    expect(fetchIndex).not.toHaveBeenCalled();
  });

  it("つなぎ直して入口が変わっていたら読み直す", async () => {
    const { reload, reconnect } = setup();
    await reconnect();
    await vi.waitFor(() => expect(reload).toHaveBeenCalledTimes(1));
  });

  it("入口が同じなら読み直さない", async () => {
    const { reload, reconnect } = setup({ next: "/assets/index-old.js" });
    await reconnect();
    await Promise.resolve();
    expect(reload).not.toHaveBeenCalled();
  });

  it("失うものがあるあいだは待ち、無くなったら読み直す", async () => {
    let safe = false;
    const { reload, timers, reconnect } = setup({ canReload: () => safe });
    await reconnect();
    await vi.waitFor(() => expect(timers).toHaveLength(1));
    timers[0]();
    expect(reload).not.toHaveBeenCalled();
    safe = true;
    timers[0]();
    expect(reload).toHaveBeenCalledTimes(1);
    expect(timers).toHaveLength(0);
  });

  it("入口が分からない画面（開発のサーバー）では見ない", async () => {
    const { store, fetchIndex } = setup({ current: null });
    store.update({ phase: "connected" });
    store.update({ phase: "disconnected" });
    store.update({ phase: "connected" });
    await Promise.resolve();
    expect(fetchIndex).not.toHaveBeenCalled();
  });
});
