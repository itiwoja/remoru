import { applyHttpFeatureGuard } from "./connect";
import { t, type Key, type Lang } from "./i18n";
import type {
  ActiveRun,
  AiModel,
  AiModels,
  AiModelsResponse,
  AiSigninStatusResponse,
  ChatAbort,
  ChatChunk,
  ChatDone,
  ChatSend,
  ChatSendResponse,
  ConnWelcome,
  Envelope,
  ErrorBody,
  ErrorCode,
  HarnessKind,
  HarnessStatus,
  HistMessage,
  Part,
} from "./protocol.gen";
import { buildPartElement, errorMessageKey, setErrorText } from "./render-message";

export interface ChatUiTransport {
  request<T = unknown>(type: string, data: unknown): Promise<T>;
  onMessage(listener: (env: Envelope) => void): () => void;
}

export interface ChatUiOptions {
  transport: ChatUiTransport;
  threadEl: HTMLElement;
  composerEl: HTMLElement;
  inputEl: HTMLTextAreaElement;
  sendBtn: HTMLButtonElement;
  effortEl: HTMLElement;
  effortBtn: HTMLButtonElement;
  effortMenu: HTMLElement;
  modelTextEl: HTMLElement;
  effortTextEl: HTMLElement;
  getLang: () => Lang;
  getSessionId: () => string | null;
  getRepoHarness: () => HarnessKind | null;
  isPlainHttp: () => boolean;
  isConnected: () => boolean;
  getCapabilities: () => HarnessKind[];
  getActiveRuns: () => ActiveRun[];
  getHistoryMessages: () => ReadonlyArray<HistMessage>;
  reloadHistory: () => void;
  onOpenSignin: () => void;
  onOpenFile: (path: string) => void;
  onFocusThread: () => void;
  notify?: (title: string, body: string, onClick: () => void) => void;
  now?: () => number;
  isInactive?: () => boolean;
  shouldSend?: (e: KeyboardEvent) => boolean;
  getThreadLabel?: (sessionId?: string) => string;
  onSelectThread?: (sessionId: string) => void;
}

export interface ChatUiController {
  submit(text: string): boolean;
  handleEnvelope(env: Envelope): void;
  setSession(sessionId: string | null, repoHarness?: HarnessKind | null): void;
  setLang(lang: Lang): void;
  setPlainHttp(v: boolean): void;
  getActiveRunId(): string | null;
  getSelection(): { harness: HarnessKind; model: string; effort: string | null } | null;
  destroy(): void;
}

interface SavedChatSelection {
  harness: HarnessKind;
  model: string;
  effort: string | null;
}

interface LiveChatRun {
  sessionId: string;
  runId: string | null;
  harness: HarnessKind | null;
  cardEl: HTMLElement;
  thinkingEl: HTMLElement;
  thinkLabelEl: HTMLElement;
  thinkStepEl: HTMLElement;
  userBubbleEl: HTMLElement | null;
  abortPending: boolean;
  abortRequested: boolean;
  rewindFromSeq: number | null;
  pendingRewindEls: HTMLElement[];
}

interface EditingState {
  sessionId: string;
  seq: number;
  wrapEl: HTMLElement;
  originalText: string;
  textareaEl: HTMLTextAreaElement;
  cancelBtn: HTMLButtonElement;
  saveBtn: HTMLButtonElement;
}

interface RunOutcome {
  status: "aborted" | "failed";
  error: ErrorBody | null;
}

const STORAGE_KEY = "remoru.chat";
const FRESH_KEY = "remoru.chat.fresh";

function readFreshMap(): Map<string, boolean> {
  const map = new Map<string, boolean>();
  try {
    const raw = JSON.parse(localStorage.getItem(FRESH_KEY) ?? "{}") as unknown;
    if (raw && typeof raw === "object") {
      for (const [k, v] of Object.entries(raw)) if (typeof v === "boolean") map.set(k, v);
    }
  } catch {
    // 壊れた値は無視
  }
  return map;
}

function writeFreshMap(map: Map<string, boolean>): void {
  try {
    localStorage.setItem(FRESH_KEY, JSON.stringify(Object.fromEntries(map)));
  } catch {
    // 保存できなくても動作は続ける
  }
}
const COPY_FEEDBACK_MS = 1_500;
const SVG_NS = "http://www.w3.org/2000/svg";
const ALL_HARNESSES: ReadonlyArray<HarnessKind> = ["pi", "opencode", "claude-code"];

function isHarnessKind(value: unknown): value is HarnessKind {
  return value === "pi" || value === "opencode" || value === "claude-code";
}

function formatHarnessName(harness: HarnessKind): string {
  if (harness === "pi") return "Pi";
  if (harness === "opencode") return "OpenCode";
  return "Claude Code";
}

function formatEffortLabel(lang: Lang, effort: string): string {
  if (effort === "low") return t(lang, "chat.effortLow");
  if (effort === "medium") return t(lang, "chat.effortMedium");
  if (effort === "high") return t(lang, "chat.effortHigh");
  if (effort === "max") return t(lang, "chat.effortMax");
  return effort;
}

function defaultShouldSend(e: KeyboardEvent): boolean {
  if (e.isComposing || e.keyCode === 229) return false;
  return e.key === "Enter" && !e.shiftKey && !e.ctrlKey && !e.metaKey && !e.altKey;
}

function defaultIsInactive(): boolean {
  if (typeof document === "undefined") return false;
  if (document.hidden) return true;
  return typeof document.hasFocus === "function" ? !document.hasFocus() : false;
}

function defaultNow(): number {
  return typeof performance !== "undefined" && typeof performance.now === "function"
    ? performance.now()
    : Date.now();
}

function extractErrorBody(err: unknown): ErrorBody | null {
  if (!err || typeof err !== "object") return null;
  const rec = err as Record<string, unknown>;
  if (typeof rec.code === "string" && typeof rec.message === "string") {
    return {
      code: rec.code as ErrorCode,
      message: rec.message,
      details: (rec.details as ErrorBody["details"]) ?? null,
    };
  }
  if (rec.error && typeof rec.error === "object") {
    const inner = rec.error as Record<string, unknown>;
    if (typeof inner.code === "string" && typeof inner.message === "string") {
      return {
        code: inner.code as ErrorCode,
        message: inner.message,
        details: (inner.details as ErrorBody["details"]) ?? null,
      };
    }
  }
  return null;
}

function isSigninErrorCode(code: ErrorCode | null | undefined): boolean {
  return code === "HARNESS_NOT_SIGNED_IN" || code === "HARNESS_UNAVAILABLE";
}

function isAiSigninStatusData(data: unknown): data is AiSigninStatusResponse {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  return Array.isArray(rec.statuses);
}

function isConnWelcomeData(data: unknown): data is ConnWelcome {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  return Array.isArray(rec.capabilities) && Array.isArray(rec.activeRuns);
}

function isChatChunkData(data: unknown): data is ChatChunk {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  return (
    typeof rec.sessionId === "string" &&
    typeof rec.runId === "string" &&
    Boolean(rec.part && typeof rec.part === "object")
  );
}

function isChatDoneData(data: unknown): data is ChatDone {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  return (
    typeof rec.sessionId === "string" &&
    typeof rec.runId === "string" &&
    (rec.status === "completed" || rec.status === "aborted" || rec.status === "failed")
  );
}

function readSavedSelections(): Record<string, SavedChatSelection> {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return {};
    }
    const out: Record<string, SavedChatSelection> = {};
    for (const [sid, val] of Object.entries(parsed as Record<string, unknown>)) {
      if (!val || typeof val !== "object" || Array.isArray(val)) continue;
      const rec = val as Record<string, unknown>;
      if (!isHarnessKind(rec.harness) || typeof rec.model !== "string") continue;
      const effort =
        rec.effort === null || typeof rec.effort === "string" ? rec.effort : null;
      out[sid] = {
        harness: rec.harness,
        model: rec.model,
        effort,
      };
    }
    return out;
  } catch {
    return {};
  }
}

function writeSavedSelection(sessionId: string, sel: SavedChatSelection): void {
  try {
    const all = readSavedSelections();
    all[sessionId] = sel;
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(all));
  } catch {
    // ストレージ制限時は無視
  }
}

function createSendArrowIcon(): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2.5");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  const path = document.createElementNS(SVG_NS, "path");
  path.setAttribute("d", "M12 19V5M5 12l7-7 7 7");
  svg.appendChild(path);
  return svg;
}

function createCopyIcon(): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  const rect = document.createElementNS(SVG_NS, "rect");
  rect.setAttribute("x", "9");
  rect.setAttribute("y", "9");
  rect.setAttribute("width", "12");
  rect.setAttribute("height", "12");
  rect.setAttribute("rx", "2");
  const path = document.createElementNS(SVG_NS, "path");
  path.setAttribute("d", "M5 15H4a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h10a1 1 0 0 1 1 1v1");
  svg.append(rect, path);
  return svg;
}

function createCheckIcon(): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  const path = document.createElementNS(SVG_NS, "path");
  path.setAttribute("d", "M20 6 9 17l-5-5");
  svg.appendChild(path);
  return svg;
}

function createEditIcon(): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  const p1 = document.createElementNS(SVG_NS, "path");
  p1.setAttribute("d", "M12 20h9");
  const p2 = document.createElementNS(SVG_NS, "path");
  p2.setAttribute("d", "M16.5 3.5a2.1 2.1 0 1 1 3 3L7 19l-4 1 1-4Z");
  svg.append(p1, p2);
  return svg;
}

function createResendIcon(): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  for (const d of [
    "M3 12a9 9 0 0 1 15.5-6.2L21 8",
    "M21 3v5h-5",
    "M21 12a9 9 0 0 1-15.5 6.2L3 16",
    "M3 21v-5h5",
  ]) {
    const p = document.createElementNS(SVG_NS, "path");
    p.setAttribute("d", d);
    svg.appendChild(p);
  }
  return svg;
}

function parsePositiveSeq(raw: string | undefined): number | null {
  if (!raw) return null;
  const n = Number(raw);
  return Number.isInteger(n) && n >= 1 ? n : null;
}

export function mountChatUi(options: ChatUiOptions): ChatUiController {
  const {
    transport,
    threadEl,
    composerEl,
    inputEl,
    sendBtn,
    effortEl,
    effortBtn,
    effortMenu,
    modelTextEl,
    effortTextEl,
  } = options;

  const ac = new AbortController();
  const { signal } = ac;
  const nowFn = options.now ?? defaultNow;
  const isInactiveFn = options.isInactive ?? defaultIsInactive;
  const shouldSendFn = options.shouldSend ?? defaultShouldSend;

  let disposed = false;
  let langOverride: Lang | null = null;
  let plainHttpOverride: boolean | null = null;
  let currentSessionId: string | null = options.getSessionId();
  let currentRepoHarness: HarnessKind | null = options.getRepoHarness();
  let capabilities: HarnessKind[] = options.getCapabilities().slice();

  let selectedHarness: HarnessKind | null = null;
  let selectedModel = "";
  let selectedEffort: string | null = null;
  const modelsByHarness = new Map<HarnessKind, AiModel[]>();
  let modelsReqSeq = 0;

  let signinStatuses: HarnessStatus[] | null = null;
  let signinError: ErrorBody | null = null;
  const confirmedFreshByKey = readFreshMap();
  let runOutcome: RunOutcome | null = null;
  let truncatedNotice = false;

  let activeRun: LiveChatRun | null = null;
  let editingState: EditingState | null = null;
  // 別スレッドへ切り替えている間、実行中の run を破棄せず退避する（sessionId → run）
  const parkedRuns = new Map<string, LiveChatRun>();
  function isTrackedRun(run: LiveChatRun): boolean {
    return activeRun === run || parkedRuns.get(run.sessionId) === run;
  }
  function untrackRun(run: LiveChatRun): void {
    if (activeRun === run) activeRun = null;
    if (parkedRuns.get(run.sessionId) === run) parkedRuns.delete(run.sessionId);
  }
  const remoteActiveRunsBySession = new Map<string, ActiveRun>();
  const notifiableRunIds = new Set<string>();
  const notifiedRunIds = new Set<string>();
  let permissionRequested = false;
  let isComposing = false;
  let isMutatingThread = false;
  const copyTimers = new Set<ReturnType<typeof setTimeout>>();

  // コンポーザー上部の案内・状態表示コンテナ
  const noticesEl = document.createElement("div");
  noticesEl.className = "chat-notices";
  noticesEl.dataset.role = "chat-notices";
  noticesEl.hidden = true;
  composerEl.insertBefore(noticesEl, composerEl.firstChild);

  const currentLang = (): Lang => langOverride ?? options.getLang();
  const currentPlainHttp = (): boolean =>
    plainHttpOverride !== null ? plainHttpOverride : options.isPlainHttp();
  const msg = (key: Key): string => t(currentLang(), key);

  function availableHarnesses(): HarnessKind[] {
    if (capabilities.length > 0) return capabilities;
    const fromOption = options.getCapabilities();
    if (fromOption.length > 0) return fromOption;
    if (currentRepoHarness) return [currentRepoHarness];
    return [...ALL_HARNESSES];
  }

  function isShellMode(): boolean {
    return inputEl.value.startsWith("!");
  }

  function isShellAbortActive(): boolean {
    return sendBtn.dataset.action === "shell-abort";
  }

  function getHarnessSignedInState(harness: HarnessKind | null): boolean | null {
    if (!harness || signinStatuses === null) return null;
    const entries = signinStatuses.filter((s) => s.harness === harness);
    if (entries.length === 0) return null;
    return entries.some((s) => s.signedIn);
  }

  function isSelectedHarnessUnsigned(): boolean {
    return getHarnessSignedInState(selectedHarness) === false;
  }

  function isHarnessContextFresh(sessionId: string | null, harness: HarnessKind | null): boolean {
    if (!sessionId || !harness) return false;
    const key = `${sessionId}:${harness}`;
    if (confirmedFreshByKey.has(key)) {
      return confirmedFreshByKey.get(key) === true;
    }
    const history = options.getHistoryMessages();
    if (history.length === 0) return false;
    return !history.some((m) => m.harness === harness);
  }

  function persistCurrentSelection(): void {
    if (!currentSessionId || !selectedHarness || !selectedModel) return;
    writeSavedSelection(currentSessionId, {
      harness: selectedHarness,
      model: selectedModel,
      effort: selectedEffort,
    });
  }

  function getSelection(): { harness: HarnessKind; model: string; effort: string | null } | null {
    if (!selectedHarness || !selectedModel) return null;
    return {
      harness: selectedHarness,
      model: selectedModel,
      effort: selectedEffort,
    };
  }

  function findSelectedModelObj(): AiModel | null {
    if (!selectedHarness) return null;
    const models = modelsByHarness.get(selectedHarness) ?? [];
    return models.find((m) => m.id === selectedModel) ?? null;
  }

  function renderEffortSummary(): void {
    const lang = currentLang();
    const sepEl = effortBtn.querySelector<HTMLElement>(".sep");
    modelTextEl.textContent = selectedModel || msg("chat.noModels");

    if (selectedEffort !== null && selectedModel) {
      effortTextEl.textContent = formatEffortLabel(lang, selectedEffort);
      if (sepEl) sepEl.hidden = false;
      effortBtn.title = `${msg("chat.model")}: ${modelTextEl.textContent} / ${msg("chat.effort")}: ${effortTextEl.textContent}`;
    } else {
      effortTextEl.textContent = "";
      if (sepEl) sepEl.hidden = true;
      effortBtn.title = `${msg("chat.model")}: ${modelTextEl.textContent}`;
    }
  }

  function renderEffortMenu(): void {
    const lang = currentLang();
    const harnesses = availableHarnesses();
    const models = selectedHarness ? (modelsByHarness.get(selectedHarness) ?? []) : [];
    const modelObj = findSelectedModelObj();
    const efforts = modelObj?.efforts ?? [];

    effortMenu.replaceChildren();

    // 1 段目：ハーネス
    const harnessTitle = document.createElement("div");
    harnessTitle.className = "effort-title";
    harnessTitle.textContent = msg("chat.harness");
    effortMenu.appendChild(harnessTitle);

    const harnessGroup = document.createElement("div");
    harnessGroup.className = "effort-harness";
    harnessGroup.setAttribute("role", "radiogroup");
    harnessGroup.setAttribute("aria-label", msg("chat.harness"));
    for (const h of harnesses) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.setAttribute("role", "menuitemradio");
      btn.setAttribute("aria-checked", String(h === selectedHarness));
      btn.dataset.harness = h;
      btn.textContent = formatHarnessName(h);
      harnessGroup.appendChild(btn);
    }
    effortMenu.appendChild(harnessGroup);

    const sep1 = document.createElement("div");
    sep1.className = "effort-sep";
    effortMenu.appendChild(sep1);

    // 2 段目：モデル（Pi の provider/モデル名 もそのまま 2 段目に並べる）
    const modelTitle = document.createElement("div");
    modelTitle.className = "effort-title";
    modelTitle.textContent = msg("chat.model");
    effortMenu.appendChild(modelTitle);

    if (models.length === 0) {
      const emptyEl = document.createElement("div");
      emptyEl.className = "effort-empty";
      emptyEl.textContent = msg("chat.noModels");
      effortMenu.appendChild(emptyEl);
    } else {
      for (const m of models) {
        const item = document.createElement("button");
        item.type = "button";
        item.className = "effort-item";
        item.setAttribute("role", "menuitemradio");
        item.setAttribute("aria-checked", String(m.id === selectedModel));
        item.dataset.model = m.id;
        const nameSpan = document.createElement("span");
        nameSpan.className = "grow name";
        nameSpan.textContent = m.id;
        item.appendChild(nameSpan);
        effortMenu.appendChild(item);
      }
    }

    // 3 段目：effort（efforts[] が空なら隠す）
    const effortSection = document.createElement("div");
    effortSection.className = "effort-section";
    effortSection.dataset.section = "effort";
    effortSection.hidden = efforts.length === 0;

    if (efforts.length > 0) {
      const sep2 = document.createElement("div");
      sep2.className = "effort-sep";
      effortSection.appendChild(sep2);

      const effortTitle = document.createElement("div");
      effortTitle.className = "effort-title";
      effortTitle.textContent = msg("chat.effort");
      effortSection.appendChild(effortTitle);

      const seg = document.createElement("div");
      seg.className = "eseg";
      seg.setAttribute("role", "radiogroup");
      seg.setAttribute("aria-label", msg("chat.effort"));
      seg.style.setProperty("--effort-cols", String(efforts.length));

      const selectedIdx = Math.max(
        0,
        selectedEffort !== null ? efforts.indexOf(selectedEffort) : 0,
      );
      const thumb = document.createElement("span");
      thumb.className = "eseg-thumb";
      thumb.setAttribute("aria-hidden", "true");
      thumb.style.transform = `translateX(${selectedIdx * 100}%)`;
      seg.appendChild(thumb);

      efforts.forEach((level, idx) => {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.setAttribute("role", "radio");
        btn.setAttribute("aria-checked", String(level === selectedEffort));
        btn.tabIndex = idx === selectedIdx ? 0 : -1;
        btn.dataset.effort = level;
        btn.textContent = formatEffortLabel(lang, level);
        seg.appendChild(btn);
      });
      effortSection.appendChild(seg);
    }

    effortMenu.appendChild(effortSection);
    renderEffortSummary();
  }

  function setEffortMenuOpen(open: boolean): void {
    effortMenu.hidden = !open;
    effortBtn.setAttribute("aria-expanded", String(open));
  }

  function applyModelsForHarness(
    harness: HarnessKind,
    models: AiModel[],
    savedForSession: SavedChatSelection | null,
    persist = false,
  ): void {
    modelsByHarness.set(harness, models);
    if (selectedHarness !== harness) return;

    if (models.length === 0) {
      selectedModel = "";
      selectedEffort = null;
      renderEffortMenu();
      syncComposerState();
      return;
    }

    let chosenModel = models[0];
    if (savedForSession && savedForSession.harness === harness) {
      const matched = models.find((m) => m.id === savedForSession.model);
      if (matched) chosenModel = matched;
    } else if (selectedModel) {
      const matched = models.find((m) => m.id === selectedModel);
      if (matched) chosenModel = matched;
    }

    selectedModel = chosenModel.id;
    if (chosenModel.efforts.length === 0) {
      selectedEffort = null;
    } else if (
      savedForSession &&
      savedForSession.harness === harness &&
      savedForSession.model === chosenModel.id &&
      savedForSession.effort !== null &&
      chosenModel.efforts.includes(savedForSession.effort)
    ) {
      selectedEffort = savedForSession.effort;
    } else if (
      chosenModel.defaultEffort !== null &&
      chosenModel.efforts.includes(chosenModel.defaultEffort)
    ) {
      selectedEffort = chosenModel.defaultEffort;
    } else {
      selectedEffort = chosenModel.efforts[0];
    }

    if (persist) {
      persistCurrentSelection();
    }
    renderEffortMenu();
    syncComposerState();
  }

  function fetchModelsForHarness(
    harness: HarnessKind,
    savedForSession: SavedChatSelection | null,
    persist = false,
  ): void {
    if (!options.isConnected()) return;
    const reqSeq = ++modelsReqSeq;
    const payload: AiModels = { harness };
    void transport
      .request<AiModelsResponse>("ai.models", payload)
      .then((res) => {
        if (disposed || reqSeq !== modelsReqSeq) return;
        const list = res && Array.isArray(res.models) ? res.models : [];
        applyModelsForHarness(harness, list, savedForSession, persist);
      })
      .catch(() => {
        if (disposed || reqSeq !== modelsReqSeq) return;
        applyModelsForHarness(harness, [], savedForSession, false);
      });
  }

  function fetchSigninStatus(): void {
    if (!options.isConnected()) return;
    void transport
      .request<AiSigninStatusResponse>("ai.signin.status", {})
      .then((res) => {
        if (disposed) return;
        if (isAiSigninStatusData(res)) {
          signinStatuses = res.statuses.slice();
          if (getHarnessSignedInState(selectedHarness) === true) {
            signinError = null;
          }
          renderNotices();
          syncComposerState();
        }
      })
      .catch(() => {
        // 切断時・未対応時は画面を壊さない
      });
  }

  function resolveInitialHarness(
    sessionId: string | null,
    repoHarness: HarnessKind | null,
  ): { harness: HarnessKind | null; saved: SavedChatSelection | null } {
    const harnesses = availableHarnesses();
    const saved = sessionId ? (readSavedSelections()[sessionId] ?? null) : null;
    if (saved && (harnesses.length === 0 || harnesses.includes(saved.harness))) {
      return { harness: saved.harness, saved };
    }
    if (repoHarness && (harnesses.length === 0 || harnesses.includes(repoHarness))) {
      return { harness: repoHarness, saved };
    }
    if (harnesses.length > 0) {
      return { harness: harnesses[0], saved };
    }
    return { harness: null, saved };
  }

  function renderNotices(): void {
    const items: HTMLElement[] = [];

    // 1. サインイン案内（未サインインまたは HARNESS_NOT_SIGNED_IN / HARNESS_UNAVAILABLE）
    const unsigned = isSelectedHarnessUnsigned();
    if (unsigned || signinError) {
      const box = document.createElement("div");
      box.className = "chat-notice err";
      box.setAttribute("role", "alert");
      box.dataset.role = "chat-signin-notice";

      const textEl = document.createElement("span");
      textEl.className = "chat-notice-text";
      if (signinError) {
        const key = errorMessageKey(signinError.code);
        setErrorText(textEl, `${msg(key)}（${msg("chat.signinRequired")}）`, signinError.message);
      } else {
        textEl.textContent = msg("chat.signinRequired");
      }

      const openBtn = document.createElement("button");
      openBtn.type = "button";
      openBtn.className = "chat-notice-btn";
      openBtn.dataset.action = "open-signin";
      openBtn.textContent = msg("chat.signinOpen");
      openBtn.addEventListener("click", () => {
        options.onOpenSignin();
      });

      box.append(textEl, openBtn);
      items.push(box);
    }

    // 2. 初めて使うハーネスの警告
    if (isHarnessContextFresh(currentSessionId, selectedHarness)) {
      const box = document.createElement("div");
      box.className = "chat-notice warn";
      box.setAttribute("role", "status");
      box.dataset.role = "chat-harness-fresh";
      const textEl = document.createElement("span");
      textEl.className = "chat-notice-text";
      textEl.textContent = msg("chat.harnessFresh");
      box.appendChild(textEl);
      items.push(box);
    }

    // 3. 中断 / 失敗ステータスとエラー表示
    if (runOutcome) {
      const box = document.createElement("div");
      box.className = runOutcome.status === "failed" ? "chat-notice err" : "chat-notice";
      box.setAttribute("role", runOutcome.status === "failed" ? "alert" : "status");
      box.dataset.role = "chat-run-status";
      box.dataset.status = runOutcome.status;

      const textEl = document.createElement("span");
      textEl.className = "chat-notice-text";
      if (runOutcome.status === "aborted") {
        textEl.textContent = msg("chat.statusAborted");
      } else if (runOutcome.error) {
        const errText = msg(errorMessageKey(runOutcome.error.code));
        setErrorText(textEl, `${msg("chat.statusFailed")}: ${errText}`, runOutcome.error.message);
      } else {
        textEl.textContent = msg("chat.statusFailed");
      }
      box.appendChild(textEl);
      items.push(box);
    }

    // 4. truncated 切り捨て案内
    if (truncatedNotice) {
      const box = document.createElement("div");
      box.className = "chat-notice";
      box.setAttribute("role", "note");
      box.dataset.role = "chat-truncated";
      const textEl = document.createElement("span");
      textEl.className = "chat-notice-text";
      textEl.textContent = msg("chat.truncated");
      box.appendChild(textEl);
      items.push(box);
    }

    noticesEl.replaceChildren(...items);
    noticesEl.hidden = items.length === 0;
  }

  function canRewindAction(): boolean {
    if (!options.isConnected()) return false;
    if (activeRun !== null) return false;
    if (!currentSessionId) return false;
    if (!getSelection()) return false;
    if (isSelectedHarnessUnsigned()) return false;
    return true;
  }

  function canRewindSend(text: string): boolean {
    return canRewindAction() && text.trim().length > 0;
  }

  function syncUserActionButtons(): void {
    const canActBase = canRewindAction();
    const wraps = threadEl.querySelectorAll<HTMLElement>(".msg-user-wrap");
    for (const wrap of Array.from(wraps)) {
      if (editingState && editingState.wrapEl === wrap) {
        editingState.saveBtn.disabled = !canRewindSend(editingState.textareaEl.value);
        continue;
      }
      const seq = parsePositiveSeq(wrap.dataset.seq);
      const canAct = seq !== null && wrap.dataset.chatLiveUser !== "1" && canActBase;
      const editBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="edit"]');
      const resendBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="resend"]');
      if (editBtn) editBtn.disabled = !canAct;
      if (resendBtn) resendBtn.disabled = !canAct;
    }
  }

  function canSubmitText(text: string): boolean {
    if (!options.isConnected()) return false;
    if (isComposing) return false;
    if (activeRun !== null) return false;
    if (!currentSessionId) return false;
    if (text.startsWith("!")) return false;
    if (text.trim().length === 0) return false;
    if (!getSelection()) return false;
    if (isSelectedHarnessUnsigned()) return false;
    return true;
  }

  function syncComposerState(): void {
    const shell = isShellMode();
    effortEl.hidden = shell;
    if (shell) {
      setEffortMenuOpen(false);
    }

    if (isShellAbortActive()) {
      return;
    }

    if (activeRun !== null) {
      const stopping = activeRun.abortPending || activeRun.abortRequested;
      const label = msg(stopping ? "chat.stopping" : "chat.abort");
      sendBtn.classList.add("chat-abort");
      sendBtn.dataset.action = "chat-abort";
      sendBtn.disabled = stopping;
      sendBtn.title = label;
      sendBtn.setAttribute("aria-label", label);
      sendBtn.replaceChildren(document.createTextNode(label));
      syncUserActionButtons();
      return;
    }

    const sendLabel = msg("chat.send");
    sendBtn.classList.remove("chat-abort");
    sendBtn.dataset.action = "send";
    sendBtn.title = sendLabel;
    sendBtn.setAttribute("aria-label", sendLabel);
    sendBtn.replaceChildren(createSendArrowIcon());

    if (shell) {
      sendBtn.disabled = inputEl.value.slice(1).trim().length === 0;
    } else {
      sendBtn.disabled = !canSubmitText(inputEl.value);
    }
    syncUserActionButtons();
  }

  function ensureThreadInner(): HTMLElement {
    let inner = threadEl.querySelector<HTMLElement>(".thread-inner");
    if (!inner) {
      threadEl.style.display = "block";
      inner = document.createElement("div");
      inner.className = "thread-inner";
      threadEl.replaceChildren(inner);
    }
    return inner;
  }

  function createLiveRun(
    sessionId: string,
    runId: string | null,
    harness: HarnessKind | null,
    userText: string | null,
    rewindFromSeq: number | null = null,
    pendingRewindEls: HTMLElement[] = [],
  ): LiveChatRun {
    isMutatingThread = true;
    let userBubbleEl: HTMLElement | null = null;
    let cardEl: HTMLElement;
    let thinkingEl: HTMLElement;
    let thinkLabelEl: HTMLElement;
    let thinkStepEl: HTMLElement;

    try {
      const inner = ensureThreadInner();

      if (userText !== null) {
        userBubbleEl = document.createElement("div");
        userBubbleEl.className = "msg-user-wrap";
        userBubbleEl.dataset.chatLiveUser = "1";
        userBubbleEl.dataset.sessionId = sessionId;
        const bubble = document.createElement("div");
        bubble.className = "msg-user";
        bubble.textContent = userText;
        userBubbleEl.appendChild(bubble);
        inner.appendChild(userBubbleEl);
      }

      cardEl = document.createElement("div");
      cardEl.className = "msg-ai";
      cardEl.dataset.chatLive = "1";
      cardEl.dataset.sessionId = sessionId;
      cardEl.dataset.runId = runId ?? "";

      thinkingEl = document.createElement("div");
      thinkingEl.className = "thinking";
      thinkingEl.setAttribute("role", "status");
      thinkingEl.dataset.role = "chat-thinking";

      const bars = document.createElement("div");
      bars.className = "think-bars";
      bars.setAttribute("aria-hidden", "true");
      for (let i = 0; i < 4; i += 1) {
        bars.appendChild(document.createElement("span"));
      }

      const body = document.createElement("div");
      body.className = "think-body";

      thinkLabelEl = document.createElement("div");
      thinkLabelEl.className = "think-label";
      thinkLabelEl.textContent = msg("chat.thinking");
      const dots = document.createElement("span");
      dots.className = "think-dots";
      dots.setAttribute("aria-hidden", "true");
      thinkLabelEl.appendChild(dots);

      thinkStepEl = document.createElement("div");
      thinkStepEl.className = "think-step";

      body.append(thinkLabelEl, thinkStepEl);
      thinkingEl.append(bars, body);
      cardEl.appendChild(thinkingEl);
      inner.appendChild(cardEl);
    } finally {
      isMutatingThread = false;
    }

    enhanceUserMessages();

    return {
      sessionId,
      runId,
      harness,
      cardEl,
      thinkingEl,
      thinkLabelEl,
      thinkStepEl,
      userBubbleEl,
      abortPending: false,
      abortRequested: false,
      rewindFromSeq,
      pendingRewindEls,
    };
  }

  function removeLiveElements(run: LiveChatRun | null): void {
    isMutatingThread = true;
    try {
      if (run) {
        run.cardEl.remove();
        run.userBubbleEl?.remove();
      }
      for (const el of Array.from(
        threadEl.querySelectorAll<HTMLElement>('[data-chat-live="1"], [data-chat-live-user="1"]'),
      )) {
        el.remove();
      }
    } finally {
      isMutatingThread = false;
    }
  }

  function applyChunkPart(run: LiveChatRun, part: Part): void {
    const startMs = nowFn();
    isMutatingThread = true;
    try {
      const renderOpts = {
        msg,
        onOpenFile: options.onOpenFile,
      };

      if (part.kind === "text") {
        const lastBeforeThinking = run.thinkingEl.previousElementSibling as HTMLElement | null;
        if (lastBeforeThinking && lastBeforeThinking.dataset.partKind === "text") {
          lastBeforeThinking.textContent = (lastBeforeThinking.textContent ?? "") + part.text;
        } else {
          const el = buildPartElement(part, renderOpts);
          run.cardEl.insertBefore(el, run.thinkingEl);
        }
      } else if (part.kind === "tool") {
        const existing = Array.from(
          run.cardEl.querySelectorAll<HTMLElement>("[data-tool-id]"),
        ).find((el) => el.dataset.toolId === part.toolId);
        const nextEl = buildPartElement(part, renderOpts);
        if (existing) {
          existing.replaceWith(nextEl);
        } else {
          run.cardEl.insertBefore(nextEl, run.thinkingEl);
        }
        if (part.state === "running") {
          run.thinkStepEl.textContent = part.summary || part.name;
        }
      } else {
        const el = buildPartElement(part, renderOpts);
        run.cardEl.insertBefore(el, run.thinkingEl);
      }

      const elapsedMs = nowFn() - startMs;
      run.cardEl.dataset.lastChunkMs = String(Math.max(0, Math.round(elapsedMs)));
    } finally {
      isMutatingThread = false;
    }
  }

  function requestNotificationPermissionIfNeeded(): void {
    if (currentPlainHttp()) return;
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
  }

  function sendNotification(done: ChatDone): void {
    if (done.status !== "completed" && done.status !== "failed") return;
    if (currentPlainHttp()) return;
    if (!notifiableRunIds.has(done.runId)) return;
    if (notifiedRunIds.has(done.runId)) return;
    if (!isInactiveFn()) return;

    notifiedRunIds.add(done.runId);
    const title = msg("chat.notificationTitle");
    const threadLabel = options.getThreadLabel?.(done.sessionId) || done.sessionId;
    const body = msg("chat.notificationBody").replace("{thread}", threadLabel);
    const onClick = () => {
      if (typeof window !== "undefined" && typeof window.focus === "function") {
        window.focus();
      }
      options.onSelectThread?.(done.sessionId);
      options.onFocusThread();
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
          if (perm === "granted") {
            showNative();
          }
        })
        .catch(() => {});
    }
  }

  function sendAbortRequest(run: LiveChatRun): void {
    if (!run.runId) return;
    run.abortRequested = true;
    syncComposerState();
    const payload: ChatAbort = { runId: run.runId };
    void transport.request("chat.abort", payload).catch(() => {
      // 既に完了していた場合などは chat.done に任せる
    });
  }

  function abortActive(): boolean {
    if (!activeRun) return false;
    if (activeRun.runId) {
      if (!activeRun.abortRequested) {
        sendAbortRequest(activeRun);
      }
      return true;
    }
    activeRun.abortPending = true;
    syncComposerState();
    return true;
  }

  function collectElementsFromSeq(fromSeq: number): HTMLElement[] {
    const inner = threadEl.querySelector<HTMLElement>(".thread-inner");
    if (!inner) return [];
    const out: HTMLElement[] = [];
    let removing = false;
    for (const child of Array.from(inner.children)) {
      const el = child as HTMLElement;
      if (
        el.classList.contains("hist-load-more-wrap") ||
        el.classList.contains("hist-no-more") ||
        el.classList.contains("hist-status")
      ) {
        continue;
      }
      if (el.dataset.chatLive === "1" || el.dataset.chatLiveUser === "1") {
        continue;
      }
      const seq = parsePositiveSeq(el.dataset.seq);
      if (seq !== null && seq >= fromSeq) {
        removing = true;
      }
      if (removing) {
        out.push(el);
      }
    }
    return out;
  }

  function submitChatRequest(text: string, rewindFromSeq: number | null): boolean {
    if (rewindFromSeq !== null) {
      if (!canRewindSend(text)) return false;
    } else if (!canSubmitText(text)) {
      return false;
    }
    const selection = getSelection();
    if (!selection || !currentSessionId) return false;

    const trimmed = text.trim();
    const sessionId = currentSessionId;

    // 編集中なら通常表示へ戻してから巻き戻し対象を隠す（失敗時に元へ戻せるようにする）
    if (editingState) {
      cancelEdit();
    }

    // 送信開始時に前回の結果・エラー表示をリセット
    runOutcome = null;
    truncatedNotice = false;
    signinError = null;

    if (rewindFromSeq === null && inputEl.value.trim() === trimmed) {
      inputEl.value = "";
    }

    requestNotificationPermissionIfNeeded();

    let pendingRewindEls: HTMLElement[] = [];
    if (rewindFromSeq !== null) {
      pendingRewindEls = collectElementsFromSeq(rewindFromSeq);
      isMutatingThread = true;
      try {
        for (const el of pendingRewindEls) {
          el.hidden = true;
          el.dataset.rewindPending = "1";
        }
      } finally {
        isMutatingThread = false;
      }
    }

    const run = createLiveRun(
      sessionId,
      null,
      selection.harness,
      trimmed,
      rewindFromSeq,
      pendingRewindEls,
    );
    activeRun = run;
    renderNotices();
    syncComposerState();

    const payload: ChatSend =
      rewindFromSeq !== null
        ? {
            sessionId,
            harness: selection.harness,
            model: selection.model,
            effort: selection.effort,
            text: trimmed,
            rewindFromSeq,
          }
        : {
            sessionId,
            harness: selection.harness,
            model: selection.model,
            effort: selection.effort,
            text: trimmed,
          };

    void transport
      .request<ChatSendResponse>("chat.send", payload)
      .then((res) => {
        if (disposed) return;
        if (!isTrackedRun(run)) return;

        if (run.pendingRewindEls.length > 0) {
          isMutatingThread = true;
          try {
            for (const el of run.pendingRewindEls) {
              // shell-ui の MutationObserver が削除済みシェルカードを再マウントしないよう属性を外す
              delete el.dataset.shellUi;
              delete el.dataset.rewindPending;
              el.remove();
            }
            run.pendingRewindEls = [];
          } finally {
            isMutatingThread = false;
          }
        }

        run.runId = res.runId;
        run.cardEl.dataset.runId = res.runId;
        notifiableRunIds.add(res.runId);
        if (run.rewindFromSeq !== null) {
          // 巻き戻しで全ハーネスの会話 ID がクリアされるため、全ハーネスを未記憶扱いに戻す
          for (const h of ALL_HARNESSES) {
            confirmedFreshByKey.set(`${sessionId}:${h}`, true);
          }
        }
        confirmedFreshByKey.set(`${sessionId}:${selection.harness}`, Boolean(res.harnessContextFresh));
        writeFreshMap(confirmedFreshByKey);
        renderNotices();

        if (run.abortPending) {
          run.abortPending = false;
          sendAbortRequest(run);
        } else {
          syncComposerState();
        }

        if (run.rewindFromSeq !== null && activeRun === run) {
          options.reloadHistory();
        }
      })
      .catch((err) => {
        if (disposed) return;
        if (!isTrackedRun(run)) return;

        const wasCurrent = activeRun === run;
        untrackRun(run);
        removeLiveElements(run);

        if (run.pendingRewindEls.length > 0) {
          isMutatingThread = true;
          try {
            for (const el of run.pendingRewindEls) {
              el.hidden = false;
              delete el.dataset.rewindPending;
            }
            run.pendingRewindEls = [];
          } finally {
            isMutatingThread = false;
          }
        }

        if (!wasCurrent) return;

        const errBody = extractErrorBody(err);
        if (errBody && isSigninErrorCode(errBody.code)) {
          signinError = errBody;
        } else {
          runOutcome = { status: "failed", error: errBody };
        }
        renderNotices();
        syncComposerState();
      });

    return true;
  }

  function submit(text: string): boolean {
    return submitChatRequest(text, null);
  }

  function restoreActiveRunForCurrentSession(): void {
    if (!currentSessionId || activeRun !== null) return;
    const remote = remoteActiveRunsBySession.get(currentSessionId);
    if (!remote || remote.kind !== "chat") return;

    const run = createLiveRun(remote.sessionId, remote.runId, selectedHarness, null);
    activeRun = run;
    syncComposerState();
  }

  function syncActiveRunsList(runs: ReadonlyArray<ActiveRun>): void {
    remoteActiveRunsBySession.clear();
    const activeChatRunIds = new Set<string>();
    for (const r of runs) {
      if (r.kind === "chat") {
        remoteActiveRunsBySession.set(r.sessionId, r);
        activeChatRunIds.add(r.runId);
      }
    }
    // conn.welcome 時点で既に終了している runId は再同期 replay 扱いとして通知対象から外す
    for (const runId of Array.from(notifiableRunIds)) {
      if (!activeChatRunIds.has(runId)) {
        notifiableRunIds.delete(runId);
      }
    }
    restoreActiveRunForCurrentSession();
  }

  function handleEnvelope(env: Envelope): void {
    if (disposed) return;

    if (env.type === "conn.welcome" && isConnWelcomeData(env.data)) {
      capabilities = env.data.capabilities.slice();
      syncActiveRunsList(env.data.activeRuns);

      if (!selectedHarness || (capabilities.length > 0 && !capabilities.includes(selectedHarness))) {
        const resolved = resolveInitialHarness(currentSessionId, currentRepoHarness);
        selectedHarness = resolved.harness;
        if (selectedHarness) {
          fetchModelsForHarness(selectedHarness, resolved.saved);
        }
      } else if (!modelsByHarness.has(selectedHarness)) {
        const saved = currentSessionId ? (readSavedSelections()[currentSessionId] ?? null) : null;
        fetchModelsForHarness(selectedHarness, saved);
      }

      fetchSigninStatus();
      renderEffortMenu();
      renderNotices();
      syncComposerState();
      return;
    }

    if (env.type === "ai.signin.status" && isAiSigninStatusData(env.data)) {
      signinStatuses = env.data.statuses.slice();
      if (getHarnessSignedInState(selectedHarness) === true) {
        signinError = null;
      }
      renderNotices();
      syncComposerState();
      return;
    }

    if (env.type === "chat.chunk" && isChatChunkData(env.data)) {
      const chunk = env.data;
      const parked = parkedRuns.get(chunk.sessionId);
      if (chunk.sessionId !== currentSessionId) {
        if (parked && parked.runId === chunk.runId) applyChunkPart(parked, chunk.part);
        return;
      }

      let run = activeRun && activeRun.runId === chunk.runId ? activeRun : null;
      if (!run && activeRun === null) {
        run = createLiveRun(chunk.sessionId, chunk.runId, selectedHarness, null);
        activeRun = run;
        syncComposerState();
      }
      if (!run) return;

      if (!threadEl.contains(run.cardEl)) {
        isMutatingThread = true;
        try {
          ensureThreadInner().appendChild(run.cardEl);
        } finally {
          isMutatingThread = false;
        }
      }
      applyChunkPart(run, chunk.part);
      return;
    }

    if (env.type === "chat.done" && isChatDoneData(env.data)) {
      const done = env.data;

      // リモート実行中マップから除去
      const remote = remoteActiveRunsBySession.get(done.sessionId);
      if (remote && remote.runId === done.runId) {
        remoteActiveRunsBySession.delete(done.sessionId);
      }

      // 通知判定（notifiableRunIds から消す前に判定する）
      sendNotification(done);
      notifiableRunIds.delete(done.runId);

      const parkedDone = parkedRuns.get(done.sessionId);
      if (parkedDone && parkedDone.runId === done.runId) {
        parkedRuns.delete(done.sessionId);
      }
      const isActiveForDone = activeRun !== null && activeRun.runId === done.runId;
      const isCurrentSession = done.sessionId === currentSessionId;

      if (isActiveForDone) {
        const finished = activeRun;
        activeRun = null;
        // 重複回避のため、reloadHistory() より前にライブカードを DOM から削除する
        removeLiveElements(finished);

        if (done.status === "aborted") {
          runOutcome = { status: "aborted", error: null };
        } else if (done.status === "failed") {
          if (done.error && isSigninErrorCode(done.error.code)) {
            signinError = done.error;
            runOutcome = null;
          } else {
            runOutcome = { status: "failed", error: done.error };
          }
        } else {
          runOutcome = null;
          signinError = null;
        }
        truncatedNotice = Boolean(done.truncated);

        renderNotices();
        syncComposerState();
        options.reloadHistory();
        return;
      }

      if (isCurrentSession) {
        // 未追跡の runId でも、表示中スレッドのライブカードがあれば削除して取り直す
        const stray = Array.from(
          threadEl.querySelectorAll<HTMLElement>('[data-chat-live="1"]'),
        ).find((el) => el.dataset.runId === done.runId);
        if (stray) {
          isMutatingThread = true;
          try {
            stray.remove();
          } finally {
            isMutatingThread = false;
          }
        }
        if (done.truncated) {
          truncatedNotice = true;
          renderNotices();
          options.reloadHistory();
        }
      }
    }
  }

  function enhanceUserMessages(): void {
    const lang = currentLang();
    const copyLabel = msg("chat.copy");
    const editLabel = msg("chat.edit");
    const resendLabel = msg("chat.resend");
    const canActBase = canRewindAction();
    const wraps = threadEl.querySelectorAll<HTMLElement>(".msg-user-wrap");

    isMutatingThread = true;
    try {
      for (const wrap of Array.from(wraps)) {
        if (editingState && editingState.wrapEl === wrap) {
          editingState.textareaEl.setAttribute("aria-label", editLabel);
          editingState.cancelBtn.textContent = msg("chat.cancel");
          editingState.saveBtn.textContent = msg("chat.send");
          editingState.saveBtn.disabled = !canRewindSend(editingState.textareaEl.value);
          continue;
        }

        let actions = wrap.querySelector<HTMLElement>(".msg-actions");
        let copyBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="copy"]');
        let editBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="edit"]');
        let resendBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="resend"]');
        let feedback = wrap.querySelector<HTMLElement>(".msg-copy-feedback");

        if (!actions) {
          actions = document.createElement("div");
          actions.className = "msg-actions";
          wrap.appendChild(actions);
        }

        if (!copyBtn) {
          copyBtn = document.createElement("button");
          copyBtn.type = "button";
          copyBtn.className = "msg-action";
          copyBtn.dataset.action = "copy";
          copyBtn.title = copyLabel;
          copyBtn.setAttribute("aria-label", copyLabel);
          copyBtn.appendChild(createCopyIcon());
          actions.appendChild(copyBtn);
        } else if (!copyBtn.classList.contains("done")) {
          copyBtn.title = copyLabel;
          copyBtn.setAttribute("aria-label", copyLabel);
        }

        if (!editBtn) {
          editBtn = document.createElement("button");
          editBtn.type = "button";
          editBtn.className = "msg-action";
          editBtn.dataset.action = "edit";
          editBtn.title = editLabel;
          editBtn.setAttribute("aria-label", editLabel);
          editBtn.appendChild(createEditIcon());
          actions.appendChild(editBtn);
        } else {
          editBtn.title = editLabel;
          editBtn.setAttribute("aria-label", editLabel);
        }

        if (!resendBtn) {
          resendBtn = document.createElement("button");
          resendBtn.type = "button";
          resendBtn.className = "msg-action";
          resendBtn.dataset.action = "resend";
          resendBtn.title = resendLabel;
          resendBtn.setAttribute("aria-label", resendLabel);
          resendBtn.appendChild(createResendIcon());
          actions.appendChild(resendBtn);
        } else {
          resendBtn.title = resendLabel;
          resendBtn.setAttribute("aria-label", resendLabel);
        }

        if (!feedback) {
          feedback = document.createElement("span");
          feedback.className = "msg-copy-feedback";
          feedback.setAttribute("role", "status");
          feedback.setAttribute("aria-live", "polite");
          feedback.hidden = true;
          actions.appendChild(feedback);
        }

        const seq = parsePositiveSeq(wrap.dataset.seq);
        const canAct = seq !== null && wrap.dataset.chatLiveUser !== "1" && canActBase;
        editBtn.disabled = !canAct;
        resendBtn.disabled = !canAct;
      }
      applyHttpFeatureGuard(threadEl, currentPlainHttp(), lang);
    } finally {
      isMutatingThread = false;
    }
  }

  function startEdit(wrap: HTMLElement): void {
    const seq = parsePositiveSeq(wrap.dataset.seq);
    if (seq === null || !currentSessionId || !canRewindAction()) return;

    if (editingState) {
      if (editingState.wrapEl === wrap) return;
      cancelEdit();
    }

    const originalText = wrap.querySelector<HTMLElement>(".msg-user")?.textContent ?? "";

    const editBox = document.createElement("div");
    editBox.className = "msg-edit";

    const textareaEl = document.createElement("textarea");
    textareaEl.dataset.editSeq = String(seq);
    textareaEl.setAttribute("aria-label", msg("chat.edit"));
    textareaEl.value = originalText;

    const bar = document.createElement("div");
    bar.className = "msg-edit-bar";

    const cancelBtn = document.createElement("button");
    cancelBtn.type = "button";
    cancelBtn.className = "btn btn-ghost";
    cancelBtn.dataset.action = "edit-cancel";
    cancelBtn.textContent = msg("chat.cancel");

    const saveBtn = document.createElement("button");
    saveBtn.type = "button";
    saveBtn.className = "btn btn-primary";
    saveBtn.dataset.action = "edit-save";
    saveBtn.dataset.seq = String(seq);
    saveBtn.textContent = msg("chat.send");
    saveBtn.disabled = !canRewindSend(originalText);

    textareaEl.addEventListener(
      "input",
      () => {
        saveBtn.disabled = !canRewindSend(textareaEl.value);
      },
      { signal },
    );

    bar.append(cancelBtn, saveBtn);
    editBox.append(textareaEl, bar);

    isMutatingThread = true;
    try {
      wrap.classList.add("editing");
      wrap.replaceChildren(editBox);
    } finally {
      isMutatingThread = false;
    }

    editingState = {
      sessionId: currentSessionId,
      seq,
      wrapEl: wrap,
      originalText,
      textareaEl,
      cancelBtn,
      saveBtn,
    };

    textareaEl.focus();
    textareaEl.setSelectionRange(textareaEl.value.length, textareaEl.value.length);
  }

  function cancelEdit(): void {
    if (!editingState) return;
    const prev = editingState;
    editingState = null;

    if (!threadEl.contains(prev.wrapEl)) return;

    isMutatingThread = true;
    try {
      prev.wrapEl.classList.remove("editing");
      const bubble = document.createElement("div");
      bubble.className = "msg-user";
      bubble.textContent = prev.originalText;
      prev.wrapEl.replaceChildren(bubble);
    } finally {
      isMutatingThread = false;
    }
    enhanceUserMessages();
  }

  function saveEdit(): void {
    if (!editingState) return;
    const { seq, textareaEl } = editingState;
    const text = textareaEl.value;
    if (!canRewindSend(text)) return;
    submitChatRequest(text, seq);
  }

  function handleResendClick(wrap: HTMLElement): void {
    const seq = parsePositiveSeq(wrap.dataset.seq);
    if (seq === null) return;
    const text = wrap.querySelector<HTMLElement>(".msg-user")?.textContent ?? "";
    if (!canRewindSend(text)) return;
    submitChatRequest(text, seq);
  }

  async function handleCopyClick(btn: HTMLButtonElement): Promise<void> {
    if (btn.disabled || currentPlainHttp()) return;
    const wrap = btn.closest<HTMLElement>(".msg-user-wrap");
    const bubble = wrap?.querySelector<HTMLElement>(".msg-user");
    const text = bubble?.textContent ?? "";
    const feedback = wrap?.querySelector<HTMLElement>(".msg-copy-feedback") ?? null;

    try {
      if (!navigator.clipboard?.writeText) {
        throw new Error("Clipboard API unavailable");
      }
      await navigator.clipboard.writeText(text);
      if (disposed) return;

      const copiedLabel = msg("chat.copied");
      btn.classList.add("done");
      btn.title = copiedLabel;
      btn.setAttribute("aria-label", copiedLabel);
      btn.replaceChildren(createCheckIcon());
      if (feedback) {
        feedback.textContent = copiedLabel;
        feedback.hidden = false;
      }

      const timer = setTimeout(() => {
        copyTimers.delete(timer);
        if (disposed) return;
        const copyLabel = msg("chat.copy");
        btn.classList.remove("done");
        btn.replaceChildren(createCopyIcon());
        if (!currentPlainHttp()) {
          btn.title = copyLabel;
          btn.setAttribute("aria-label", copyLabel);
        }
        if (feedback) {
          feedback.textContent = "";
          feedback.hidden = true;
        }
      }, COPY_FEEDBACK_MS);
      copyTimers.add(timer);
    } catch {
      if (disposed) return;
      const failLabel = msg("chat.copyFailed");
      btn.title = failLabel;
      if (feedback) {
        feedback.textContent = failLabel;
        feedback.hidden = false;
      }
    }
  }

  function ensureActiveRunRemounted(): void {
    if (!activeRun || !currentSessionId || activeRun.sessionId !== currentSessionId) return;
    if (threadEl.firstElementChild?.classList.contains("loader")) return;
    if (threadEl.contains(activeRun.cardEl)) return;

    isMutatingThread = true;
    try {
      const inner = ensureThreadInner();
      inner.appendChild(activeRun.cardEl);
    } finally {
      isMutatingThread = false;
    }
  }

  const threadObserver = new MutationObserver(() => {
    if (disposed || isMutatingThread) return;
    if (editingState && !threadEl.contains(editingState.wrapEl)) {
      editingState = null;
    }
    ensureActiveRunRemounted();
    enhanceUserMessages();
    renderNotices();
  });
  threadObserver.observe(threadEl, { childList: true, subtree: true });

  // ---------- DOM イベント ----------
  inputEl.addEventListener(
    "compositionstart",
    () => {
      isComposing = true;
    },
    { signal },
  );
  inputEl.addEventListener(
    "compositionend",
    () => {
      isComposing = false;
      syncComposerState();
    },
    { signal },
  );
  inputEl.addEventListener(
    "input",
    () => {
      syncComposerState();
    },
    { signal },
  );
  inputEl.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      if (isComposing || e.isComposing || e.keyCode === 229) return;
      if (!shouldSendFn(e)) return;
      if (isShellMode()) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      submit(inputEl.value);
    },
    { capture: true, signal },
  );

  sendBtn.addEventListener(
    "click",
    (e: MouseEvent) => {
      if (isShellAbortActive()) return;
      if (activeRun !== null) {
        e.preventDefault();
        e.stopImmediatePropagation();
        abortActive();
        return;
      }
      if (isShellMode()) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      submit(inputEl.value);
    },
    { capture: true, signal },
  );

  threadEl.addEventListener(
    "click",
    (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      const actionBtn = target?.closest<HTMLButtonElement>("button[data-action]");
      if (!actionBtn) return;
      const action = actionBtn.dataset.action;
      if (action === "copy") {
        void handleCopyClick(actionBtn);
        return;
      }
      if (action === "edit") {
        const wrap = actionBtn.closest<HTMLElement>(".msg-user-wrap");
        if (wrap) startEdit(wrap);
        return;
      }
      if (action === "resend") {
        const wrap = actionBtn.closest<HTMLElement>(".msg-user-wrap");
        if (wrap) handleResendClick(wrap);
        return;
      }
      if (action === "edit-cancel") {
        cancelEdit();
        return;
      }
      if (action === "edit-save") {
        saveEdit();
      }
    },
    { signal },
  );

  threadEl.addEventListener(
    "input",
    (e: Event) => {
      if (editingState && e.target === editingState.textareaEl) {
        editingState.saveBtn.disabled = !canRewindSend(editingState.textareaEl.value);
      }
    },
    { signal },
  );

  threadEl.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      if (!editingState || e.target !== editingState.textareaEl) return;
      if (e.key === "Escape") {
        e.stopPropagation();
        cancelEdit();
        return;
      }
      if (e.isComposing || e.keyCode === 229) return;
      if (shouldSendFn(e)) {
        e.preventDefault();
        e.stopPropagation();
        saveEdit();
      }
    },
    { signal },
  );

  effortBtn.addEventListener(
    "click",
    (e: MouseEvent) => {
      e.stopPropagation();
      setEffortMenuOpen(Boolean(effortMenu.hidden));
    },
    { signal },
  );

  effortMenu.addEventListener(
    "click",
    (e: MouseEvent) => {
      e.stopPropagation();
      const target = e.target as HTMLElement | null;
      if (!target) return;

      const harnessBtn = target.closest<HTMLButtonElement>("[data-harness]");
      if (harnessBtn?.dataset.harness && isHarnessKind(harnessBtn.dataset.harness)) {
        const nextHarness = harnessBtn.dataset.harness;
        if (nextHarness !== selectedHarness) {
          selectedHarness = nextHarness;
          selectedModel = "";
          selectedEffort = null;
          signinError = null;
          renderEffortMenu();
          renderNotices();
          syncComposerState();
          const saved = currentSessionId ? (readSavedSelections()[currentSessionId] ?? null) : null;
          fetchModelsForHarness(nextHarness, saved, true);
        }
        return;
      }

      const modelBtn = target.closest<HTMLButtonElement>("[data-model]");
      if (modelBtn?.dataset.model) {
        const nextModelId = modelBtn.dataset.model;
        if (nextModelId !== selectedModel) {
          selectedModel = nextModelId;
          const mObj = findSelectedModelObj();
          if (!mObj || mObj.efforts.length === 0) {
            selectedEffort = null;
          } else if (mObj.defaultEffort && mObj.efforts.includes(mObj.defaultEffort)) {
            selectedEffort = mObj.defaultEffort;
          } else {
            selectedEffort = mObj.efforts[0];
          }
          persistCurrentSelection();
          renderEffortMenu();
          syncComposerState();
        }
        return;
      }

      const effortItem = target.closest<HTMLButtonElement>("[data-effort]");
      if (effortItem?.dataset.effort) {
        const nextEffort = effortItem.dataset.effort;
        if (nextEffort !== selectedEffort) {
          selectedEffort = nextEffort;
          persistCurrentSelection();
          renderEffortMenu();
        }
      }
    },
    { signal },
  );

  effortMenu.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        setEffortMenuOpen(false);
        effortBtn.focus();
      }
    },
    { signal },
  );

  document.addEventListener(
    "click",
    () => {
      if (!effortMenu.hidden) {
        setEffortMenuOpen(false);
      }
    },
    { signal },
  );

  const unsubMessage = transport.onMessage(handleEnvelope);

  // ---------- 初期セットアップ ----------
  function initForSession(sessionId: string | null, repoHarness: HarnessKind | null): void {
    currentSessionId = sessionId;
    currentRepoHarness = repoHarness;
    editingState = null;
    runOutcome = null;
    truncatedNotice = false;
    signinError = null;

    if (activeRun && activeRun.sessionId !== sessionId) {
      const prev = activeRun;
      activeRun = null;
      parkedRuns.set(prev.sessionId, prev);
      removeLiveElements(prev);
    }
    if (sessionId && activeRun === null) {
      const back = parkedRuns.get(sessionId);
      if (back) {
        parkedRuns.delete(sessionId);
        activeRun = back;
      }
    }

    const resolved = resolveInitialHarness(sessionId, repoHarness);
    selectedHarness = resolved.harness;
    selectedModel = "";
    selectedEffort = null;

    renderEffortMenu();
    if (selectedHarness) {
      fetchModelsForHarness(selectedHarness, resolved.saved);
    }
    restoreActiveRunForCurrentSession();
    renderNotices();
    syncComposerState();
  }

  for (const r of options.getActiveRuns()) {
    if (r.kind === "chat") {
      remoteActiveRunsBySession.set(r.sessionId, r);
    }
  }
  initForSession(currentSessionId, currentRepoHarness);
  fetchSigninStatus();
  enhanceUserMessages();

  return {
    submit,
    handleEnvelope,
    setSession(sessionId, repoHarness) {
      const nextRepoHarness =
        repoHarness !== undefined ? repoHarness : options.getRepoHarness();
      initForSession(sessionId, nextRepoHarness);
    },
    setLang(lang) {
      langOverride = lang;
      if (activeRun) {
        activeRun.thinkLabelEl.textContent = msg("chat.thinking");
        const dots = document.createElement("span");
        dots.className = "think-dots";
        dots.setAttribute("aria-hidden", "true");
        activeRun.thinkLabelEl.appendChild(dots);
      }
      renderEffortMenu();
      renderNotices();
      syncComposerState();
      enhanceUserMessages();
    },
    setPlainHttp(v) {
      plainHttpOverride = v;
      enhanceUserMessages();
    },
    getActiveRunId() {
      return activeRun?.runId ?? null;
    },
    getSelection,
    destroy() {
      if (disposed) return;
      disposed = true;
      ac.abort();
      unsubMessage();
      threadObserver.disconnect();
      for (const timer of copyTimers) {
        clearTimeout(timer);
      }
      copyTimers.clear();
      noticesEl.remove();
    },
  };
}
