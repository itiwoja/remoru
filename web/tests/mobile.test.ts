import { afterEach, describe, expect, it, vi } from "vitest";
import {
  COMPACT_WIDTH_QUERY,
  createBackGuard,
  decideSwipe,
  isLandscapePhone,
  isMobileLayout,
  isPortraitPhone,
  LANDSCAPE_QUERY,
  MOBILE_QUERY,
  onMobileLayoutChange,
  PORTRAIT_QUERY,
} from "../src/layout/mobile";

function stubMatchMedia(matching: string[]): void {
  vi.stubGlobal("matchMedia", (q: string) => ({
    matches: matching.includes(q),
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  }));
}

describe("mobile layout", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("縦向きのスマホ", () => {
    stubMatchMedia([MOBILE_QUERY, COMPACT_WIDTH_QUERY, PORTRAIT_QUERY]);
    expect(isMobileLayout()).toBe(true);
    expect(isPortraitPhone()).toBe(true);
    expect(isLandscapePhone()).toBe(false);
  });

  it("折りたたみ展開時など幅 960px 以下のコンパクト画面はドロワー", () => {
    stubMatchMedia([MOBILE_QUERY, COMPACT_WIDTH_QUERY]);
    expect(isMobileLayout()).toBe(true);
    expect(isPortraitPhone()).toBe(false);
    expect(isLandscapePhone()).toBe(false);
  });

  it("横向きのスマホもドロワー", () => {
    stubMatchMedia([MOBILE_QUERY, LANDSCAPE_QUERY]);
    expect(isMobileLayout()).toBe(true);
    expect(isPortraitPhone()).toBe(false);
    expect(isLandscapePhone()).toBe(true);
  });

  it("デスクトップは false", () => {
    stubMatchMedia([]);
    expect(isMobileLayout()).toBe(false);
    expect(isPortraitPhone()).toBe(false);
    expect(isLandscapePhone()).toBe(false);
  });

  it("変化を購読して外せる", () => {
    const add = vi.fn();
    const remove = vi.fn();
    vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener: add, removeEventListener: remove }));
    const cb = vi.fn();
    const stop = onMobileLayoutChange(cb);
    (add.mock.calls[0][1] as () => void)();
    expect(cb).toHaveBeenCalledWith(true);
    stop();
    expect(remove).toHaveBeenCalled();
  });
});

describe("decideSwipe", () => {
  const base = { startX: 5, dx: 80, dy: 10, drawerOpen: false, inDrawer: false };

  it("左端からの右スワイプで開く", () => {
    expect(decideSwipe(base)).toBe("open");
  });
  it("左端から離れて始めたら開かない", () => {
    expect(decideSwipe({ ...base, startX: 120 })).toBeNull();
  });
  it("縦スクロールっぽい動きは無視する", () => {
    expect(decideSwipe({ ...base, dx: 80, dy: 50 })).toBeNull();
    expect(decideSwipe({ ...base, dx: 60, dy: 30 })).toBeNull();
  });
  it("短い動きは無視する", () => {
    expect(decideSwipe({ ...base, dx: 50 })).toBeNull();
  });
  it("開いたドロワーの左スワイプで閉じる", () => {
    expect(decideSwipe({ startX: 200, dx: -90, dy: 5, drawerOpen: true, inDrawer: true })).toBe("close");
  });
  it("ドロワーの外で始めた左スワイプは閉じない", () => {
    expect(decideSwipe({ startX: 200, dx: -90, dy: 5, drawerOpen: true, inDrawer: false })).toBeNull();
  });
  it("開いているときの右スワイプは何もしない", () => {
    expect(decideSwipe({ startX: 5, dx: 90, dy: 0, drawerOpen: true, inDrawer: true })).toBeNull();
  });
  it("閉じているときの左スワイプは何もしない", () => {
    expect(decideSwipe({ ...base, dx: -90 })).toBeNull();
  });
});

describe("createBackGuard", () => {
  function setup(opts: { enabled?: boolean } = {}) {
    const target = new EventTarget();
    const calls: string[] = [];
    let layers = 0;
    const history = {
      pushState: () => calls.push("push"),
      // 実際のブラウザと同じく、back() は後から popstate を起こす
      back: () => {
        calls.push("back");
        queueMicrotask(() => target.dispatchEvent(new Event("popstate")));
      },
    };
    const guard = createBackGuard({
      enabled: () => opts.enabled ?? true,
      hasLayer: () => layers > 0,
      closeTop: () => {
        layers--;
        calls.push("close");
        guard.sync();
      },
      history,
      target,
    });
    return {
      guard,
      calls,
      target,
      open: () => {
        layers++;
        guard.sync();
      },
      closeByUi: () => {
        layers--;
        guard.sync();
      },
      pressBack: () => target.dispatchEvent(new Event("popstate")),
      layers: () => layers,
    };
  }

  it("開いたら履歴を 1 つだけ積む", () => {
    const t = setup();
    t.open();
    t.open();
    expect(t.calls).toEqual(["push"]);
  });

  it("戻るでいちばん上を閉じ、まだ開いていれば積み直す", () => {
    const t = setup();
    t.open();
    t.open();
    t.pressBack();
    expect(t.layers()).toBe(1);
    expect(t.calls).toEqual(["push", "close", "push"]);
    t.pressBack();
    expect(t.layers()).toBe(0);
    expect(t.calls).toEqual(["push", "close", "push", "close"]);
  });

  it("画面の操作で閉じたら積んだ履歴を戻し、その popstate では閉じない", async () => {
    const t = setup();
    t.open();
    t.closeByUi();
    await Promise.resolve();
    expect(t.calls).toEqual(["push", "back"]);
    // 次に開いたときはまた積める
    t.open();
    expect(t.calls).toEqual(["push", "back", "push"]);
  });

  it("スマホでないときは何もしない", () => {
    const t = setup({ enabled: false });
    t.open();
    t.pressBack();
    expect(t.calls).toEqual([]);
    expect(t.layers()).toBe(1);
  });
});
