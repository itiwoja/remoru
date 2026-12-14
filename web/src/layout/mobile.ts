/**
 * スマホ向けレイアウトの判定。CSS（styles/mobile-shell.css）と同じ境目を使う。
 * 縦向きは幅 720px 以下、横向きは高さ 500px 以下（landscape）。
 * サイドバーをドロワーにするのは、縦向きと「幅 800px 未満の横向き」。
 * 幅 800px 以上の横向き（landscape-wide）は、細いレール＋サイドバーを並べる（デスクトップと同じ開閉）。
 */
export const PORTRAIT_QUERY = "(max-width: 720px)";
export const LANDSCAPE_QUERY = "(max-height: 500px) and (orientation: landscape)";
/** 横向きで、ドロワーを使わずに並べられる幅がある */
export const LANDSCAPE_WIDE_QUERY = `${LANDSCAPE_QUERY} and (min-width: 800px)`;
/** 横向きで、ドロワーにする幅（800px 未満。小数の幅でも隙間ができないようにする） */
export const LANDSCAPE_NARROW_QUERY = `${LANDSCAPE_QUERY} and (max-width: 799.98px)`;
/** サイドバーをドロワーにする画面 */
export const MOBILE_QUERY = `${PORTRAIT_QUERY}, ${LANDSCAPE_NARROW_QUERY}`;

function matches(query: string): boolean {
  return typeof window.matchMedia === "function" && window.matchMedia(query).matches;
}

/** サイドバーをドロワーにする画面か（縦向き、または幅の狭い横向き） */
export function isMobileLayout(): boolean {
  return matches(MOBILE_QUERY);
}

/** 上のバーを出す画面か（縦向きのスマホだけ） */
export function isPortraitPhone(): boolean {
  return matches(PORTRAIT_QUERY);
}

/** 幅のある横向きのスマホか（ドロワーを使わず、サイドバーを横に並べる） */
export function isLandscapeWide(): boolean {
  return matches(LANDSCAPE_WIDE_QUERY);
}

/** ドロワーにする画面に入る・出るときに呼ぶ。購読を外す関数を返す */
export function onMobileLayoutChange(cb: (mobile: boolean) => void): () => void {
  if (typeof window.matchMedia !== "function") return () => {};
  const mq = window.matchMedia(MOBILE_QUERY);
  const handler = (): void => cb(mq.matches);
  mq.addEventListener("change", handler);
  return () => mq.removeEventListener("change", handler);
}

// ---------- 横スワイプでドロワーを開閉する ----------

/** 左端からこの距離（px）以内で始めたスワイプだけ「開く」とみなす */
export const SWIPE_EDGE_PX = 20;
/** 横にこの距離（px）より動いたら判定する */
export const SWIPE_MIN_DX = 50;

export type SwipeAction = "open" | "close" | null;

/**
 * スワイプの結果から、ドロワーを開く・閉じる・何もしないを決める（純粋関数）。
 * 縦スクロールは無視する（|dx| > 50 かつ |dx| > 2|dy| のときだけ動く）。
 * 閉じる側は、開いているドロワー（か背景）の上で始めたスワイプだけ（inDrawer）。
 */
export function decideSwipe(input: {
  startX: number;
  dx: number;
  dy: number;
  drawerOpen: boolean;
  inDrawer: boolean;
}): SwipeAction {
  const { startX, dx, dy, drawerOpen, inDrawer } = input;
  if (Math.abs(dx) <= SWIPE_MIN_DX || Math.abs(dx) <= 2 * Math.abs(dy)) return null;
  if (!drawerOpen) return dx > 0 && startX <= SWIPE_EDGE_PX ? "open" : null;
  return dx < 0 && inDrawer ? "close" : null;
}

/**
 * 画面の左端からの右スワイプでドロワーを開き、開いているドロワーの左スワイプで閉じる。
 * listener は passive で preventDefault しないので、スクロールや文字の選択はそのまま使える。
 * 購読を外す関数を返す。
 */
export function mountDrawerSwipe(opts: {
  enabled: () => boolean;
  isOpen: () => boolean;
  setOpen: (open: boolean) => void;
  /** 開いているドロワーとして扱う要素（サイドバーと背景） */
  drawerEls: HTMLElement[];
  signal?: AbortSignal;
}): void {
  let start: { x: number; y: number; inDrawer: boolean } | null = null;
  const onStart = (e: TouchEvent): void => {
    if (e.touches.length !== 1 || !opts.enabled()) {
      start = null;
      return;
    }
    const t = e.touches[0];
    const target = e.target instanceof Node ? e.target : null;
    start = {
      x: t.clientX,
      y: t.clientY,
      inDrawer: target !== null && opts.drawerEls.some((el) => el.contains(target)),
    };
  };
  const onEnd = (e: TouchEvent): void => {
    const s = start;
    start = null;
    if (!s || e.changedTouches.length === 0 || !opts.enabled()) return;
    // 文字を選んでいる最中のドラッグは、ドロワーの操作にしない
    const sel = typeof getSelection === "function" ? getSelection() : null;
    if (sel && !sel.isCollapsed) return;
    const t = e.changedTouches[0];
    const action = decideSwipe({
      startX: s.x,
      dx: t.clientX - s.x,
      dy: t.clientY - s.y,
      drawerOpen: opts.isOpen(),
      inDrawer: s.inDrawer,
    });
    if (action) opts.setOpen(action === "open");
  };
  const onCancel = (): void => {
    start = null;
  };
  document.addEventListener("touchstart", onStart, { passive: true, signal: opts.signal });
  document.addEventListener("touchend", onEnd, { passive: true, signal: opts.signal });
  document.addEventListener("touchcancel", onCancel, { passive: true, signal: opts.signal });
}

/** 戻る操作で閉じるための履歴の操作（テストで差し替える） */
export interface BackHistory {
  pushState(data: unknown, unused: string): void;
  back(): void;
}

export interface BackGuardOptions {
  /** 戻るで閉じるもの（ドロワー・モーダルなど）が開いているか */
  hasLayer: () => boolean;
  /** いちばん上のものを 1 つ閉じる */
  closeTop: () => void;
  /** 戻るを横取りしてよい画面か（スマホのときだけ） */
  enabled: () => boolean;
  history?: BackHistory;
  target?: EventTarget;
}

export interface BackGuard {
  /** 開閉が変わったあとに呼ぶ。開いていれば履歴を 1 つ積み、閉じたら積んだぶんを戻す */
  sync(): void;
  destroy(): void;
}

/**
 * スマホの「戻る」（ブラウザの戻る・Android の戻る）で、ドロワーやモーダルを閉じる。
 * 何か開いている間だけ履歴に印を 1 つ積み、popstate で上から 1 つ閉じる。
 */
export function createBackGuard(options: BackGuardOptions): BackGuard {
  const hist = options.history ?? window.history;
  const target = options.target ?? window;
  let pushed = false;
  // 自分で back() したときの popstate は閉じる操作に数えない
  let ignorePops = 0;

  function sync(): void {
    const want = options.enabled() && options.hasLayer();
    if (want && !pushed) {
      hist.pushState({ remoruLayer: true }, "");
      pushed = true;
    } else if (!want && pushed) {
      pushed = false;
      ignorePops++;
      hist.back();
    }
  }

  function onPop(): void {
    if (ignorePops > 0) {
      ignorePops--;
      return;
    }
    if (!pushed) return;
    pushed = false;
    if (options.hasLayer()) options.closeTop();
    sync();
  }

  target.addEventListener("popstate", onPop);
  return {
    sync,
    destroy: () => target.removeEventListener("popstate", onPop),
  };
}
