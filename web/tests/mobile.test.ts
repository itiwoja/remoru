import { afterEach, describe, expect, it, vi } from "vitest";
import {
  decideSwipe,
  isLandscapeWide,
  isMobileLayout,
  isPortraitPhone,
  LANDSCAPE_NARROW_QUERY,
  LANDSCAPE_WIDE_QUERY,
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
    stubMatchMedia([MOBILE_QUERY, PORTRAIT_QUERY]);
    expect(isMobileLayout()).toBe(true);
    expect(isPortraitPhone()).toBe(true);
  });

  it("横向きのスマホは上のバーなし", () => {
    stubMatchMedia([MOBILE_QUERY, LANDSCAPE_NARROW_QUERY]);
    expect(isMobileLayout()).toBe(true);
    expect(isPortraitPhone()).toBe(false);
  });

  it("幅のある横向きはドロワーにしない", () => {
    stubMatchMedia([LANDSCAPE_WIDE_QUERY]);
    expect(isMobileLayout()).toBe(false);
    expect(isLandscapeWide()).toBe(true);
    expect(isPortraitPhone()).toBe(false);
  });

  it("デスクトップは false", () => {
    stubMatchMedia([]);
    expect(isMobileLayout()).toBe(false);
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
