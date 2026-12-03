import type { Scheduler } from "./conn";
import { t, type Key, type Lang } from "./i18n";
import type {
  AiSigninBegin,
  AiSigninBeginResponse,
  AiSigninStatusResponse,
  AiSigninToken,
  Envelope,
  ErrorCode,
  HarnessKind,
  HarnessStatus,
} from "./protocol.gen";
import { errorMessageKey } from "./render-message";

export interface AiSigninTarget {
  harness: HarnessKind;
  provider: string | null;
}

export type AiSigninBeginResult = AiSigninBeginResponse | AiSigninStatusResponse;

export interface AiSigninClient {
  getStatus?: () => Promise<AiSigninStatusResponse>;
  beginSignin?: (req: AiSigninBegin) => Promise<AiSigninBeginResult>;
  submitToken?: (req: AiSigninToken) => Promise<AiSigninStatusResponse | void>;
}

export interface AiSigninOptions {
  root?: HTMLElement;
  client?: AiSigninClient;
  lang?: Lang;
  isPlainHttp?: boolean;
  isConnected?: () => boolean;
  scheduler?: Scheduler;
  copyText?: (text: string) => Promise<void>;
  onStatusChange?: (statuses: ReadonlyArray<HarnessStatus>) => void;
}

export interface AiSigninController {
  setLang: (lang: Lang) => void;
  setPlainHttp: (plainHttp: boolean) => void;
  handleStatus: (statuses: ReadonlyArray<HarnessStatus>) => void;
  handleEnvelope: (env: Envelope) => void;
  getStatuses: () => ReadonlyArray<HarnessStatus>;
  getSelectedTarget: () => AiSigninTarget | null;
  selectTarget: (harness: HarnessKind, provider: string | null) => void;
  onOpen: () => void;
  onClose: () => void;
  dispose: () => void;
}

type FlowState = "idle" | "issuing" | "waiting" | "expired" | "completed" | "error";

const MAX_TIMEOUT_MS = 2_147_483_647;
const COPY_FEEDBACK_MS = 1_500;

function defaultScheduler(): Scheduler {
  return {
    setTimeout(fn, ms) {
      return globalThis.setTimeout(fn, ms);
    },
    clearTimeout(id) {
      globalThis.clearTimeout(id as ReturnType<typeof setTimeout>);
    },
  };
}

function defaultCopyText(text: string): Promise<void> {
  if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
    return navigator.clipboard.writeText(text);
  }
  return Promise.reject(new Error("Clipboard API unavailable"));
}

export function isSafeAuthUrl(raw: string): boolean {
  try {
    const parsed = new URL(raw);
    return parsed.protocol === "https:" || parsed.protocol === "http:";
  } catch {
    return false;
  }
}

export function isAiSigninStatusResponse(data: unknown): data is AiSigninStatusResponse {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  if (!Array.isArray(rec.statuses)) return false;
  return rec.statuses.every((item) => {
    if (!item || typeof item !== "object") return false;
    const s = item as Record<string, unknown>;
    return (
      (s.harness === "pi" || s.harness === "opencode" || s.harness === "claude-code") &&
      (s.provider === null || s.provider === undefined || typeof s.provider === "string") &&
      typeof s.signedIn === "boolean"
    );
  });
}

export function isAiSigninBeginResponse(data: unknown): data is AiSigninBeginResponse {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  return (
    typeof rec.authUrl === "string" &&
    (rec.userCode === null || rec.userCode === undefined || typeof rec.userCode === "string") &&
    typeof rec.expiresIn === "number" &&
    Number.isFinite(rec.expiresIn)
  );
}

function formatHarnessName(harness: HarnessKind): string {
  if (harness === "pi") return "Pi";
  if (harness === "opencode") return "OpenCode";
  return "Claude Code";
}

function formatTargetLabel(target: AiSigninTarget): string {
  const base = formatHarnessName(target.harness);
  return target.provider ? `${base} (${target.provider})` : base;
}

function sameTarget(a: AiSigninTarget | null, b: AiSigninTarget | null): boolean {
  if (!a || !b) return false;
  return a.harness === b.harness && (a.provider ?? null) === (b.provider ?? null);
}

function formatTemplate(template: string, vars: Record<string, string>): string {
  let out = template;
  for (const [k, v] of Object.entries(vars)) {
    out = out.replace(`{${k}}`, v);
  }
  return out;
}

function extractErrorCode(err: unknown): ErrorCode | null {
  if (!err || typeof err !== "object") return null;
  const rec = err as Record<string, unknown>;
  if (typeof rec.code === "string") {
    return rec.code as ErrorCode;
  }
  if (rec.error && typeof rec.error === "object") {
    const inner = rec.error as Record<string, unknown>;
    if (typeof inner.code === "string") {
      return inner.code as ErrorCode;
    }
  }
  return null;
}

function requireEl<T extends HTMLElement>(root: ParentNode, id: string): T {
  const el = root.querySelector<T>(`#${id}`);
  if (!el) throw new Error(`Missing required element #${id}`);
  return el;
}

export function mountAiSignin(options: AiSigninOptions = {}): AiSigninController {
  const root =
    options.root ??
    (typeof document !== "undefined" ? document.getElementById("aiSigninSection") : null);
  if (!root) {
    throw new Error("Missing required element #aiSigninSection");
  }

  const client: AiSigninClient = options.client ?? {};
  const scheduler = options.scheduler ?? defaultScheduler();
  const copyText = options.copyText ?? defaultCopyText;
  const ac = new AbortController();
  const { signal } = ac;

  // DOM 要素参照
  const titleEl = requireEl<HTMLElement>(root, "aiSigninTitle");
  const descEl = requireEl<HTMLElement>(root, "aiSigninDesc");
  const listEl = requireEl<HTMLElement>(root, "aiSigninList");
  const panelEl = requireEl<HTMLElement>(root, "aiSigninPanel");
  const targetTitleEl = requireEl<HTMLElement>(root, "aiSigninTargetTitle");
  const successEl = requireEl<HTMLElement>(root, "aiSigninSuccess");
  const errorEl = requireEl<HTMLElement>(root, "aiSigninError");
  const methodBrowserLabelEl = requireEl<HTMLElement>(root, "aiSigninMethodBrowserLabel");
  const methodBrowserDescEl = requireEl<HTMLElement>(root, "aiSigninMethodBrowserDesc");
  const beginBtn = requireEl<HTMLButtonElement>(root, "aiSigninBeginBtn");
  const retryBtn = requireEl<HTMLButtonElement>(root, "aiSigninRetryBtn");
  const flowEl = requireEl<HTMLElement>(root, "aiSigninFlow");
  const urlLabelEl = requireEl<HTMLElement>(root, "aiSigninUrlLabel");
  const urlTextEl = requireEl<HTMLElement>(root, "aiSigninUrlText");
  const openUrlLink = requireEl<HTMLAnchorElement>(root, "aiSigninOpenUrl");
  const copyUrlBtn = requireEl<HTMLButtonElement>(root, "aiSigninCopyUrl");
  const codeWrapEl = requireEl<HTMLElement>(root, "aiSigninCodeWrap");
  const codeLabelEl = requireEl<HTMLElement>(root, "aiSigninCodeLabel");
  const codeTextEl = requireEl<HTMLElement>(root, "aiSigninCodeText");
  const copyCodeBtn = requireEl<HTMLButtonElement>(root, "aiSigninCopyCode");
  const waitingEl = requireEl<HTMLElement>(root, "aiSigninWaiting");
  const expiredEl = requireEl<HTMLElement>(root, "aiSigninExpired");
  const tokenForm = requireEl<HTMLFormElement>(root, "aiSigninTokenForm");
  const methodTokenLabelEl = requireEl<HTMLElement>(root, "aiSigninMethodTokenLabel");
  const methodTokenDescEl = requireEl<HTMLElement>(root, "aiSigninMethodTokenDesc");
  const tokenInput = requireEl<HTMLInputElement>(root, "aiSigninTokenInput");
  const tokenSubmitBtn = requireEl<HTMLButtonElement>(root, "aiSigninTokenSubmit");

  // 状態
  let lang: Lang = options.lang ?? "ja";
  let plainHttp = options.isPlainHttp ?? false;
  let isOpen = !root.closest("[hidden]");
  let disposed = false;

  let statuses: HarnessStatus[] = [];
  let loadingStatus = false;
  let selectedTarget: AiSigninTarget | null = null;

  let openGen = 0;
  let flowGen = 0;
  let flowState: FlowState = "idle";
  let beginPending = false;
  let tokenPending = false;
  let activeAuthUrl: string | null = null;
  let activeUserCode: string | null = null;
  let errorKey: Key | null = null;
  let successVisible = false;

  let expiryTimer: unknown = null;
  let urlCopied = false;
  let codeCopied = false;
  let urlCopyTimer: unknown = null;
  let codeCopyTimer: unknown = null;

  const msg = (key: Key): string => t(lang, key);

  function clearExpiryTimer(): void {
    if (expiryTimer !== null) {
      scheduler.clearTimeout(expiryTimer);
      expiryTimer = null;
    }
  }

  function clearCopyFeedback(): void {
    if (urlCopyTimer !== null) {
      scheduler.clearTimeout(urlCopyTimer);
      urlCopyTimer = null;
    }
    if (codeCopyTimer !== null) {
      scheduler.clearTimeout(codeCopyTimer);
      codeCopyTimer = null;
    }
    urlCopied = false;
    codeCopied = false;
  }

  function clearFlowDom(): void {
    urlTextEl.textContent = "";
    openUrlLink.removeAttribute("href");
    codeTextEl.textContent = "";
    tokenInput.value = "";
    errorEl.removeAttribute("title");
  }

  function resetFlowState(): void {
    flowGen += 1;
    clearExpiryTimer();
    clearCopyFeedback();
    flowState = "idle";
    beginPending = false;
    tokenPending = false;
    activeAuthUrl = null;
    activeUserCode = null;
    errorKey = null;
    successVisible = false;
    clearFlowDom();
  }

  function applyCopyButtonState(btn: HTMLButtonElement, copied: boolean, defaultKey: Key): void {
    btn.textContent = msg(copied ? "chat.copied" : defaultKey);
    if (plainHttp) {
      btn.disabled = true;
      btn.setAttribute("aria-disabled", "true");
      btn.title = msg("conn.httpWarning");
      btn.dataset.httpDisabled = "true";
    } else {
      btn.disabled = false;
      btn.removeAttribute("aria-disabled");
      btn.removeAttribute("title");
      delete btn.dataset.httpDisabled;
    }
  }

  function renderList(): void {
    listEl.setAttribute("aria-label", msg("aiSignin.listLabel"));
    listEl.replaceChildren();

    if (loadingStatus && statuses.length === 0) {
      const empty = document.createElement("div");
      empty.className = "ai-signin-empty";
      empty.dataset.role = "ai-signin-loading";
      empty.textContent = msg("aiSignin.loading");
      listEl.appendChild(empty);
      return;
    }

    if (statuses.length === 0) {
      const empty = document.createElement("div");
      empty.className = "ai-signin-empty";
      empty.dataset.role = "ai-signin-empty";
      empty.textContent = msg("aiSignin.empty");
      listEl.appendChild(empty);
      return;
    }

    for (const entry of statuses) {
      const row = document.createElement("div");
      row.className = "ai-signin-row";
      row.setAttribute("role", "listitem");
      row.dataset.harness = entry.harness;
      if (entry.provider !== null) {
        row.dataset.provider = entry.provider;
      }
      row.dataset.signedIn = String(entry.signedIn);
      if (sameTarget(selectedTarget, { harness: entry.harness, provider: entry.provider })) {
        row.dataset.selected = "true";
      }

      const info = document.createElement("div");
      info.className = "ai-signin-row-info";

      const nameEl = document.createElement("span");
      nameEl.className = "ai-signin-harness";
      nameEl.textContent = formatHarnessName(entry.harness);
      info.appendChild(nameEl);

      if (entry.provider) {
        const providerEl = document.createElement("span");
        providerEl.className = "ai-signin-provider";
        providerEl.textContent = entry.provider;
        info.appendChild(providerEl);
      }

      const badge = document.createElement("span");
      badge.className = entry.signedIn
        ? "ai-signin-badge signed-in"
        : "ai-signin-badge not-signed-in";
      badge.dataset.role = "ai-signin-status";
      badge.textContent = msg(entry.signedIn ? "aiSignin.signedIn" : "aiSignin.notSignedIn");

      const selectBtn = document.createElement("button");
      selectBtn.type = "button";
      selectBtn.className = "btn btn-ghost ai-signin-select-btn";
      selectBtn.dataset.selectHarness = entry.harness;
      if (entry.provider !== null) {
        selectBtn.dataset.selectProvider = entry.provider;
      }
      selectBtn.textContent = msg(entry.signedIn ? "aiSignin.reSignIn" : "aiSignin.signIn");

      row.append(info, badge, selectBtn);
      listEl.appendChild(row);
    }
  }

  function renderPanel(): void {
    if (!selectedTarget) {
      panelEl.hidden = true;
      clearFlowDom();
      return;
    }

    panelEl.hidden = false;
    targetTitleEl.textContent = formatTemplate(msg("aiSignin.targetTitle"), {
      target: formatTargetLabel(selectedTarget),
    });

    successEl.hidden = !successVisible;
    successEl.textContent = successVisible ? msg("aiSignin.completed") : "";

    errorEl.hidden = errorKey === null;
    errorEl.textContent = errorKey ? msg(errorKey) : "";
    errorEl.removeAttribute("title");

    // 方法1: ブラウザ認証
    methodBrowserLabelEl.textContent = msg("aiSignin.methodBrowser");
    methodBrowserDescEl.textContent = msg("aiSignin.methodBrowserDesc");
    beginBtn.textContent = msg(beginPending ? "aiSignin.issuing" : "aiSignin.beginBtn");
    beginBtn.disabled = beginPending || tokenPending;
    beginBtn.hidden = flowState === "expired";

    retryBtn.textContent = msg("aiSignin.retry");
    retryBtn.disabled = beginPending || tokenPending;
    retryBtn.hidden = flowState !== "expired";

    const showFlow = flowState === "waiting" && activeAuthUrl !== null;
    flowEl.hidden = !showFlow;
    if (showFlow && activeAuthUrl !== null) {
      urlLabelEl.textContent = msg("aiSignin.authUrlLabel");
      urlTextEl.textContent = activeAuthUrl;
      openUrlLink.textContent = msg("aiSignin.openBrowser");
      openUrlLink.href = activeAuthUrl;
      applyCopyButtonState(copyUrlBtn, urlCopied, "aiSignin.copyUrl");

      if (activeUserCode !== null) {
        codeWrapEl.hidden = false;
        codeLabelEl.textContent = msg("aiSignin.userCodeLabel");
        codeTextEl.textContent = activeUserCode;
        applyCopyButtonState(copyCodeBtn, codeCopied, "aiSignin.copyCode");
      } else {
        codeWrapEl.hidden = true;
        codeTextEl.textContent = "";
      }

      waitingEl.textContent = msg("aiSignin.waiting");
    } else {
      urlTextEl.textContent = "";
      openUrlLink.removeAttribute("href");
      codeWrapEl.hidden = true;
      codeTextEl.textContent = "";
      waitingEl.textContent = "";
    }

    expiredEl.hidden = flowState !== "expired";
    expiredEl.textContent = flowState === "expired" ? msg("aiSignin.expired") : "";

    // 方法2: API キー / トークン登録
    methodTokenLabelEl.textContent = msg("aiSignin.methodToken");
    methodTokenDescEl.textContent = msg("aiSignin.methodTokenDesc");
    tokenInput.placeholder = msg("aiSignin.tokenPlaceholder");
    tokenInput.setAttribute("aria-label", msg("aiSignin.tokenLabel"));
    tokenInput.disabled = tokenPending;
    tokenSubmitBtn.textContent = msg(tokenPending ? "aiSignin.submitting" : "aiSignin.submitToken");
    tokenSubmitBtn.disabled = tokenPending || beginPending;
  }

  function render(): void {
    if (disposed) return;
    titleEl.textContent = msg("aiSignin.title");
    descEl.textContent = msg("aiSignin.desc");
    renderList();
    renderPanel();
  }

  function selectTarget(harness: HarnessKind, provider: string | null): void {
    if (disposed) return;
    const next: AiSigninTarget = { harness, provider: provider ?? null };
    if (!sameTarget(selectedTarget, next)) {
      resetFlowState();
      selectedTarget = next;
    }
    render();
  }

  async function startBeginFlow(): Promise<void> {
    if (disposed || !isOpen || !selectedTarget || beginPending || tokenPending) return;
    if (options.isConnected && !options.isConnected()) {
      errorKey = "aiSignin.disconnected";
      successVisible = false;
      render();
      return;
    }
    if (!client.beginSignin) return;

    const target: AiSigninTarget = { ...selectedTarget };
    const reqGen = ++flowGen;
    clearExpiryTimer();
    clearCopyFeedback();
    beginPending = true;
    flowState = "issuing";
    activeAuthUrl = null;
    activeUserCode = null;
    errorKey = null;
    successVisible = false;
    render();

    try {
      const res = await client.beginSignin({
        harness: target.harness,
        provider: target.provider,
      });
      if (disposed || !isOpen || reqGen !== flowGen) return;

      beginPending = false;
      if (isAiSigninStatusResponse(res)) {
        handleStatus(res.statuses);
        if (flowState === "issuing") {
          flowState = "idle";
          render();
        }
        return;
      }

      if (!isAiSigninBeginResponse(res) || !isSafeAuthUrl(res.authUrl)) {
        flowState = "error";
        activeAuthUrl = null;
        activeUserCode = null;
        errorKey = "aiSignin.invalidUrl";
        render();
        return;
      }

      if (res.expiresIn <= 0) {
        flowState = "expired";
        activeAuthUrl = null;
        activeUserCode = null;
        errorKey = null;
        render();
        return;
      }

      flowState = "waiting";
      activeAuthUrl = res.authUrl;
      activeUserCode =
        typeof res.userCode === "string" && res.userCode.length > 0 ? res.userCode : null;
      errorKey = null;

      const delayMs = Math.min(Math.max(1, Math.round(res.expiresIn * 1000)), MAX_TIMEOUT_MS);
      expiryTimer = scheduler.setTimeout(() => {
        expiryTimer = null;
        if (disposed || !isOpen || reqGen !== flowGen) return;
        flowState = "expired";
        activeAuthUrl = null;
        activeUserCode = null;
        clearCopyFeedback();
        render();
      }, delayMs);

      render();
    } catch (err) {
      if (disposed || !isOpen || reqGen !== flowGen) return;
      beginPending = false;
      flowState = "error";
      activeAuthUrl = null;
      activeUserCode = null;
      const code = extractErrorCode(err);
      errorKey = errorMessageKey(code);
      render();
    }
  }

  async function submitTokenForm(): Promise<void> {
    if (disposed || !isOpen || !selectedTarget || tokenPending || beginPending) return;

    const rawToken = tokenInput.value.trim();
    // 入力欄に残さないよう、送信の成否にかかわらず即座に消去する
    tokenInput.value = "";

    if (!rawToken) {
      errorKey = "aiSignin.tokenEmpty";
      successVisible = false;
      render();
      tokenInput.focus();
      return;
    }

    if (options.isConnected && !options.isConnected()) {
      errorKey = "aiSignin.disconnected";
      successVisible = false;
      render();
      return;
    }
    if (!client.submitToken) return;

    const target: AiSigninTarget = { ...selectedTarget };
    const reqGen = ++flowGen;
    clearExpiryTimer();
    clearCopyFeedback();
    activeAuthUrl = null;
    activeUserCode = null;
    flowState = "idle";
    tokenPending = true;
    errorKey = null;
    successVisible = false;
    render();

    try {
      const res = await client.submitToken({
        harness: target.harness,
        provider: target.provider,
        token: rawToken,
      });
      if (disposed || !isOpen || reqGen !== flowGen) return;

      tokenPending = false;
      tokenInput.value = "";

      if (isAiSigninStatusResponse(res)) {
        applyStatuses(res.statuses);
        const matched = statuses.find(
          (s) => s.harness === target.harness && (s.provider ?? null) === target.provider,
        );
        if (matched?.signedIn) {
          flowState = "completed";
          successVisible = true;
          errorKey = null;
        } else {
          flowState = "error";
          successVisible = false;
          errorKey = "error.harnessNotSignedIn";
        }
      }
      render();
    } catch (err) {
      if (disposed || !isOpen || reqGen !== flowGen) return;
      tokenPending = false;
      tokenInput.value = "";
      flowState = "error";
      successVisible = false;
      const code = extractErrorCode(err);
      errorKey = errorMessageKey(code);
      render();
    }
  }

  function applyStatuses(nextStatuses: ReadonlyArray<HarnessStatus>): void {
    statuses = nextStatuses.map((s) => ({
      harness: s.harness,
      provider: s.provider ?? null,
      signedIn: Boolean(s.signedIn),
    }));
    options.onStatusChange?.(statuses);
  }

  function handleStatus(nextStatuses: ReadonlyArray<HarnessStatus>): void {
    if (disposed) return;
    const prevMatched = selectedTarget
      ? statuses.find((s) =>
          sameTarget(selectedTarget, { harness: s.harness, provider: s.provider }),
        )
      : undefined;
    const wasSignedIn = Boolean(prevMatched?.signedIn);

    applyStatuses(nextStatuses);

    if (selectedTarget) {
      const matched = statuses.find((s) =>
        sameTarget(selectedTarget, { harness: s.harness, provider: s.provider }),
      );
      const activeBrowserFlow =
        flowState === "waiting" || flowState === "issuing" || flowState === "expired";
      if (matched?.signedIn && (activeBrowserFlow || !wasSignedIn)) {
        if (activeBrowserFlow) {
          flowGen += 1;
          beginPending = false;
        }
        clearExpiryTimer();
        clearCopyFeedback();
        activeAuthUrl = null;
        activeUserCode = null;
        flowState = "completed";
        errorKey = null;
        successVisible = true;
      }
    }

    render();
  }

  function handleEnvelope(env: Envelope): void {
    if (disposed) return;
    if (env.type === "ai.signin.status" && !env.error && isAiSigninStatusResponse(env.data)) {
      handleStatus(env.data.statuses);
    }
  }

  function handleCopy(kind: "url" | "code"): void {
    if (disposed || plainHttp) return;
    const value = kind === "url" ? activeAuthUrl : activeUserCode;
    if (!value) return;

    const reqGen = flowGen;
    void copyText(value)
      .then(() => {
        if (disposed || !isOpen || reqGen !== flowGen) return;
        if (kind === "url") {
          if (urlCopyTimer !== null) scheduler.clearTimeout(urlCopyTimer);
          urlCopied = true;
          renderPanel();
          urlCopyTimer = scheduler.setTimeout(() => {
            urlCopyTimer = null;
            urlCopied = false;
            if (!disposed) renderPanel();
          }, COPY_FEEDBACK_MS);
        } else {
          if (codeCopyTimer !== null) scheduler.clearTimeout(codeCopyTimer);
          codeCopied = true;
          renderPanel();
          codeCopyTimer = scheduler.setTimeout(() => {
            codeCopyTimer = null;
            codeCopied = false;
            if (!disposed) renderPanel();
          }, COPY_FEEDBACK_MS);
        }
      })
      .catch(() => {
        if (disposed || !isOpen || reqGen !== flowGen) return;
        errorKey = "aiSignin.copyFailed";
        renderPanel();
      });
  }

  function onOpen(): void {
    if (disposed) return;
    isOpen = true;
    const myOpenGen = ++openGen;
    render();

    if (!client.getStatus) return;
    if (options.isConnected && !options.isConnected()) return;

    loadingStatus = statuses.length === 0;
    if (loadingStatus) render();

    void client
      .getStatus()
      .then((res) => {
        if (disposed || !isOpen || myOpenGen !== openGen) return;
        loadingStatus = false;
        if (isAiSigninStatusResponse(res)) {
          handleStatus(res.statuses);
        } else {
          render();
        }
      })
      .catch(() => {
        if (disposed || !isOpen || myOpenGen !== openGen) return;
        loadingStatus = false;
        render();
      });
  }

  function onClose(): void {
    if (disposed) return;
    isOpen = false;
    openGen += 1;
    loadingStatus = false;
    resetFlowState();
    render();
  }

  // イベント登録
  listEl.addEventListener(
    "click",
    (e: MouseEvent) => {
      const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>(
        "[data-select-harness]",
      );
      if (!btn?.dataset.selectHarness) return;
      const harness = btn.dataset.selectHarness as HarnessKind;
      const provider = btn.dataset.selectProvider ?? null;
      selectTarget(harness, provider);
    },
    { signal },
  );

  beginBtn.addEventListener("click", () => void startBeginFlow(), { signal });
  retryBtn.addEventListener("click", () => void startBeginFlow(), { signal });
  copyUrlBtn.addEventListener("click", () => handleCopy("url"), { signal });
  copyCodeBtn.addEventListener("click", () => handleCopy("code"), { signal });
  tokenForm.addEventListener(
    "submit",
    (e: Event) => {
      e.preventDefault();
      void submitTokenForm();
    },
    { signal },
  );

  render();

  return {
    setLang(nextLang: Lang) {
      if (lang === nextLang) return;
      lang = nextLang;
      render();
    },
    setPlainHttp(nextPlainHttp: boolean) {
      if (plainHttp === nextPlainHttp) return;
      plainHttp = nextPlainHttp;
      renderPanel();
    },
    handleStatus,
    handleEnvelope,
    getStatuses() {
      return statuses.slice();
    },
    getSelectedTarget() {
      return selectedTarget ? { ...selectedTarget } : null;
    },
    selectTarget,
    onOpen,
    onClose,
    dispose() {
      if (disposed) return;
      disposed = true;
      isOpen = false;
      openGen += 1;
      resetFlowState();
      ac.abort();
    },
  };
}
