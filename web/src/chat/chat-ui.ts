import { applyHttpFeatureGuard } from "../conn";
import { setRunningSessions } from "../core/running-sessions";
import { markdownSource, setMarkdown } from "../markdown";
import {
  buildPartElement,
  defaultShouldSend,
  errorMessageKey,
  extractErrorBody,
  formatHarnessName,
  iconCheck,
  iconCopy,
  iconEdit,
  iconResend,
  iconChevDown,
  iconSendArrow,
  isToolSupersededByEdit,
  type Key,
  type Lang,
  setErrorText,
  t,
  fillUserBubble,
  userContentOf,
} from "../core";
import { type AddImageError, createAttachmentTray, IMAGE_TYPES, imageFilesOf } from "./attachments";
import type {
  ActiveRun,
  AiCommand,
  AiCommands,
  AiCommandsResponse,
  AiModel,
  AiModels,
  AiModelsResponse,
  ChatAbort,
  ChatCompact,
  ChatCompactResponse,
  ChatNew,
  ChatResume,
  ChatSend,
  ChatSendResponse,
  Envelope,
  ErrorBody,
  HarnessKind,
  HistMessage,
  Part,
  ToolState,
} from "../protocol.gen";
import {
  isChatChunkData,
  isChatDoneData,
  isConnWelcomeData,
  parsePositiveSeq,
} from "./guards";
import { createRunNotifier } from "./notifier";
import {
  isHarnessKind,
  readSavedSelections,
  type SavedChatSelection,
  writeSavedSelection,
} from "./storage";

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
  /** 入力欄の「要約」ボタン（`chat.compact`）。無ければ要約を出さない */
  compactBtn?: HTMLButtonElement | null;
  compactLabelEl?: HTMLElement | null;
  /** 入力欄の添付ボタン（画像を選ぶ）。無ければファイル選択は出さない（貼り付け・ドロップは使える） */
  attachBtn?: HTMLButtonElement | null;
  getLang: () => Lang;
  getSessionId: () => string | null;
  getRepoHarness: () => HarnessKind | null;
  isPlainHttp: () => boolean;
  isConnected: () => boolean;
  getCapabilities: () => HarnessKind[];
  getActiveRuns: () => ActiveRun[];
  getHistoryMessages: () => ReadonlyArray<HistMessage>;
  reloadHistory: () => void;
  onOpenFile: (path: string) => void;
  onFocusThread: () => void;
  notify?: (title: string, body: string, onClick: () => void) => void;
  now?: () => number;
  isInactive?: () => boolean;
  shouldSend?: (e: KeyboardEvent) => boolean;
  /**
   * `/` 始まりの入力をローカルで処理する（画面設定の変更など）。
   * 戻り値が非 null なら送信せず、その文言を案内として出す。null なら通常どおり送る。
   */
  onSlashCommand?: (text: string) => string | null;
  /** 入力中の `/` コマンドの候補（↑↓・Enter・Tab・クリックで選ぶ）。入力全体を置き換える形で返す */
  getSlashSuggestions?: (text: string) => SlashSuggestion[];
  /** ハーネス側で使えるスラッシュコマンドが取れたら知らせる（セッションごとに差し替わる） */
  onHarnessSlashCommands?: (commands: ReadonlyArray<AiCommand>) => void;
  getThreadLabel?: (sessionId?: string) => string;
  onSelectThread?: (sessionId: string) => void;
}

/** スラッシュコマンドの補完候補1つ */
export interface SlashSuggestion {
  /** 選んだときに入力全体を置き換える文字列 */
  insertText: string;
  label: string;
  detail?: string;
}

export interface ChatUiController {
  submit(text: string): boolean;
  handleEnvelope(env: Envelope): void;
  setSession(sessionId: string | null, repoHarness?: HarnessKind | null): void;
  setLang(lang: Lang): void;
  setPlainHttp(v: boolean): void;
  getActiveRunId(): string | null;
  getSelection(): { harness: HarnessKind; model: string; effort: string | null } | null;
  /** モデルの一覧を取り直す（プロバイダーを登録・削除したあと） */
  reloadModels(): void;
  destroy(): void;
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
  /** 要約だけの実行 */
  compact: boolean;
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

const COPY_FEEDBACK_MS = 1_500;
const ALL_HARNESSES: ReadonlyArray<HarnessKind> = ["pi", "claude-code", "antigravity"];

// Pi の thinking level の並び（ホストが ai.models の efforts[] を作るときと同じ順序）
const THINKING_LEVELS: ReadonlyArray<string> = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

// Pi の clampThinkingLevel と同じ寄せ方：そのまま使えれば維持し、使えなければ上位から近い段、
// なければ下位から近い段に寄せる。使える段が無ければ null
function clampEffort(efforts: string[], requested: string | null): string | null {
  if (efforts.length === 0) return null;
  if (requested !== null && efforts.includes(requested)) return requested;
  if (requested !== null) {
    const idx = THINKING_LEVELS.indexOf(requested);
    if (idx >= 0) {
      for (let i = idx; i < THINKING_LEVELS.length; i += 1) {
        if (efforts.includes(THINKING_LEVELS[i])) return THINKING_LEVELS[i];
      }
      for (let i = idx - 1; i >= 0; i -= 1) {
        if (efforts.includes(THINKING_LEVELS[i])) return THINKING_LEVELS[i];
      }
    }
  }
  return null;
}

function defaultEffortOf(model: AiModel): string | null {
  if (model.defaultEffort !== null && model.efforts.includes(model.defaultEffort)) {
    return model.defaultEffort;
  }
  return model.efforts[0] ?? null;
}

function formatEffortLabel(lang: Lang, effort: string): string {
  // 一覧はハーネスが返す（ハードコードしない）。知っている段階だけ訳し、知らないものはそのまま出す
  if (effort === "off") return t(lang, "chat.effortOff");
  if (effort === "minimal") return t(lang, "chat.effortMinimal");
  if (effort === "xhigh") return t(lang, "chat.effortXhigh");
  if (effort === "low") return t(lang, "chat.effortLow");
  if (effort === "medium") return t(lang, "chat.effortMedium");
  if (effort === "high") return t(lang, "chat.effortHigh");
  if (effort === "max") return t(lang, "chat.effortMax");
  return effort;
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
  const compactBtn = options.compactBtn ?? null;
  const compactLabelEl = options.compactLabelEl ?? null;
  const attachBtn = options.attachBtn ?? null;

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
  // スライダーをドラッグした直後の click を二重に処理しないための印
  let suppressEffortClick = false;
  const modelsByHarness = new Map<HarnessKind, AiModel[]>();
  // ハーネスごとの ai.models の要求の番号（古い応答を捨てる）
  const modelsReqSeq = new Map<HarnessKind, number>();
  let commandsReqSeq = 0;
  // セッションとハーネスごとに最後に取れたハーネス側コマンド（取り直すあいだも候補を出しておく）
  const commandsBySession = new Map<string, ReadonlyArray<AiCommand>>();
  const commandsKey = (sessionId: string, harness: HarnessKind | null): string =>
    `${sessionId}\u0000${harness ?? ""}`;

  let runOutcome: RunOutcome | null = null;
  let truncatedNotice = false;
  // スラッシュコマンドの結果（次の通常送信かセッション切替まで残す）
  let localNotice: string | null = null;
  // 画像を足せなかった理由（次に足せたとき・送信・セッション切替まで残す）
  let attachError: AddImageError | null = null;
  let localCommandPending = false;
  // 入力中のスラッシュコマンド候補の表示状態
  let slashItems: SlashSuggestion[] = [];
  let slashIndex = 0;
  let slashSuppressed = false;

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
    publishRunningSessions();
  }
  const remoteActiveRunsBySession = new Map<string, ActiveRun>();
  /** 動いている session をサイドバーへ知らせる（実行の開始・終了・切り替えのたびに呼ぶ） */
  function publishRunningSessions(): void {
    const ids = new Set<string>();
    if (activeRun) ids.add(activeRun.sessionId);
    for (const sid of parkedRuns.keys()) ids.add(sid);
    for (const sid of remoteActiveRunsBySession.keys()) ids.add(sid);
    setRunningSessions(ids);
  }
  let isComposing = false;
  let isMutatingThread = false;
  const copyTimers = new Set<ReturnType<typeof setTimeout>>();

  // コンポーザー上部の案内・状態表示コンテナ
  const noticesEl = document.createElement("div");
  noticesEl.className = "chat-notices";
  noticesEl.dataset.role = "chat-notices";
  noticesEl.hidden = true;
  composerEl.insertBefore(noticesEl, composerEl.firstChild);

  // スラッシュコマンドの候補（入力欄の上に浮く）。入力欄の直前に置く
  const slashMenuEl = document.createElement("div");
  slashMenuEl.className = "slash-menu";
  slashMenuEl.id = "chat-slash-menu";
  slashMenuEl.dataset.role = "chat-slash-menu";
  slashMenuEl.setAttribute("role", "listbox");
  slashMenuEl.hidden = true;
  (inputEl.parentElement ?? composerEl).insertBefore(slashMenuEl, inputEl);
  inputEl.setAttribute("aria-autocomplete", "list");

  // 送る前の画像（入力欄の上に縮小表示する）
  const tray = createAttachmentTray(() => {
    if (!disposed) syncComposerState();
  });
  (inputEl.parentElement ?? composerEl).insertBefore(tray.el, inputEl);
  const fileInputEl = document.createElement("input");
  fileInputEl.type = "file";
  fileInputEl.accept = IMAGE_TYPES.join(",");
  fileInputEl.multiple = true;
  fileInputEl.hidden = true;
  fileInputEl.dataset.role = "chat-attach-input";
  composerEl.appendChild(fileInputEl);

  const currentLang = (): Lang => langOverride ?? options.getLang();
  const currentPlainHttp = (): boolean =>
    plainHttpOverride !== null ? plainHttpOverride : options.isPlainHttp();
  const msg = (key: Key): string => t(currentLang(), key);
  const imageLabel = (n: number): string => msg("chat.imageLabel").replace("{n}", String(n));
  const notifier = createRunNotifier({
    isPlainHttp: currentPlainHttp,
    isInactive: isInactiveFn,
    title: () => msg("chat.notificationTitle"),
    bodyTemplate: () => msg("chat.notificationBody"),
    getThreadLabel: options.getThreadLabel,
    onClick: (sessionId) => {
      options.onSelectThread?.(sessionId);
      options.onFocusThread();
    },
    notify: options.notify,
  });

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

  function selectEffort(level: string): void {
    if (level === selectedEffort) return;
    selectedEffort = level;
    persistCurrentSelection();
    renderEffortMenu();
  }

  function renderEffortSummary(): void {
    const lang = currentLang();
    const sepEl = effortBtn.querySelector<HTMLElement>(".sep");
    const modelName = findSelectedModelObj()?.name || selectedModel;
    modelTextEl.textContent = modelName || msg("chat.noModels");
    const modelLabel =
      selectedHarness && selectedModel
        ? `${formatHarnessName(selectedHarness)} · ${modelName}`
        : modelTextEl.textContent;

    if (selectedEffort !== null && selectedModel) {
      effortTextEl.textContent = formatEffortLabel(lang, selectedEffort);
      if (sepEl) sepEl.hidden = false;
      effortBtn.title = `${msg("chat.model")}: ${modelLabel} / ${msg("chat.effort")}: ${effortTextEl.textContent}`;
    } else {
      effortTextEl.textContent = "";
      if (sepEl) sepEl.hidden = true;
      effortBtn.title = `${msg("chat.model")}: ${modelLabel}`;
    }
  }

  function renderEffortMenu(): void {
    const lang = currentLang();
    const modelObj = findSelectedModelObj();
    const efforts = modelObj?.efforts ?? [];
    // 作り直してもモデルの段のスクロール位置は保つ（選んだら先頭へ戻らないように）
    const prevScrollTop = effortMenu.querySelector<HTMLElement>(".effort-models")?.scrollTop ?? 0;

    effortMenu.replaceChildren();

    // 1 段目：ハーネスごとの見出し（Pi / Claude Code / Antigravity）の下にそのモデルを並べる。
    // モデルを選ぶとハーネスも決まる。モデルは正式なモデル名（name）で並べ、ID は title に出す
    // モデルが多いハーネス（Pi は数十）でもメニューが画面からはみ出さないよう、この段だけ縦に送る
    const list = document.createElement("div");
    list.className = "effort-models";
    for (const h of availableHarnesses()) {
      const group = document.createElement("div");
      group.className = "effort-group";
      group.dataset.harness = h;
      group.setAttribute("role", "group");
      const title = document.createElement("div");
      title.className = "effort-title";
      title.textContent = formatHarnessName(h);
      group.setAttribute("aria-label", title.textContent);
      group.appendChild(title);
      const models = modelsByHarness.get(h);
      if (!models || models.length === 0) {
        const emptyEl = document.createElement("div");
        emptyEl.className = "effort-empty";
        emptyEl.textContent = msg(models ? "chat.noModels" : "chat.modelsLoading");
        group.appendChild(emptyEl);
      }
      for (const m of models ?? []) {
        const item = document.createElement("button");
        item.type = "button";
        item.className = "effort-item";
        item.setAttribute("role", "menuitemradio");
        item.setAttribute("aria-checked", String(h === selectedHarness && m.id === selectedModel));
        item.dataset.harness = h;
        item.dataset.model = m.id;
        const nameSpan = document.createElement("span");
        nameSpan.className = "grow name";
        nameSpan.textContent = m.name || m.id;
        nameSpan.title = m.id;
        item.appendChild(nameSpan);
        group.appendChild(item);
      }
      list.appendChild(group);
    }
    effortMenu.appendChild(list);
    list.scrollTop = prevScrollTop;

    // 2 段目：effort（efforts[] が空なら隠す）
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

      // スライダー：軌道の上の点が段で、白いサムが選んでいる点に乗り、その文言がサムの上に出る
      const seg = document.createElement("div");
      seg.className = "eslider";
      seg.setAttribute("role", "radiogroup");
      seg.setAttribute("aria-label", msg("chat.effort"));
      seg.style.setProperty("--effort-cols", String(efforts.length));

      const selectedIdx = Math.max(
        0,
        selectedEffort !== null ? efforts.indexOf(selectedEffort) : 0,
      );
      const label = document.createElement("span");
      label.className = "eslider-label";
      label.setAttribute("aria-hidden", "true");
      label.style.transform = `translateX(${selectedIdx * 100}%)`;
      label.textContent = formatEffortLabel(lang, efforts[selectedIdx] ?? "");
      seg.appendChild(label);

      const rail = document.createElement("div");
      rail.className = "eslider-rail";
      const track = document.createElement("span");
      track.className = "eslider-track";
      track.setAttribute("aria-hidden", "true");
      rail.appendChild(track);
      const thumb = document.createElement("span");
      thumb.className = "eslider-thumb";
      thumb.setAttribute("aria-hidden", "true");
      thumb.style.transform = `translateX(${selectedIdx * 100}%) translateY(-50%)`;
      rail.appendChild(thumb);

      efforts.forEach((level, idx) => {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.setAttribute("role", "radio");
        btn.setAttribute("aria-checked", String(level === selectedEffort));
        btn.setAttribute("aria-label", formatEffortLabel(lang, level));
        btn.title = formatEffortLabel(lang, level);
        btn.tabIndex = idx === selectedIdx ? 0 : -1;
        btn.dataset.effort = level;
        const dot = document.createElement("span");
        dot.className = "eslider-dot";
        dot.setAttribute("aria-hidden", "true");
        btn.appendChild(dot);
        rail.appendChild(btn);
      });
      seg.appendChild(rail);

      // ドラッグでも選べる。ドラッグ中はサムと文言だけ動かし、離したときに保存して作り直す
      let dragging = false;
      const showIndex = (idx: number): void => {
        const level = efforts[idx];
        if (!level) return;
        selectedEffort = level;
        thumb.style.transform = `translateX(${idx * 100}%) translateY(-50%)`;
        label.style.transform = `translateX(${idx * 100}%)`;
        label.textContent = formatEffortLabel(lang, level);
      };
      const pickIndex = (clientX: number): number => {
        const rect = rail.getBoundingClientRect();
        if (rect.width === 0) return selectedIdx;
        const ratio = Math.min(1, Math.max(0, (clientX - rect.left) / rect.width));
        return Math.round(ratio * (efforts.length - 1));
      };
      rail.addEventListener("pointerdown", (e) => {
        if (e.pointerType === "mouse" && e.button !== 0) return;
        dragging = true;
        suppressEffortClick = false;
        try {
          rail.setPointerCapture(e.pointerId);
        } catch {
          // つかめなくてもクリックで選べる
        }
        showIndex(pickIndex(e.clientX));
      });
      rail.addEventListener("pointermove", (e) => {
        if (dragging) showIndex(pickIndex(e.clientX));
      });
      const endDrag = (): void => {
        if (!dragging) return;
        dragging = false;
        persistCurrentSelection();
        renderEffortMenu();
        // このあと来る click はドラッグのものなので捨てる（来なかったときは時間で戻す）
        suppressEffortClick = true;
        setTimeout(() => {
          suppressEffortClick = false;
        }, 0);
      };
      rail.addEventListener("pointerup", endDrag);
      rail.addEventListener("pointercancel", endDrag);
      effortSection.appendChild(seg);
    }

    effortMenu.appendChild(effortSection);
    renderEffortSummary();
  }

  function setEffortMenuOpen(open: boolean): void {
    effortMenu.hidden = !open;
    effortBtn.setAttribute("aria-expanded", String(open));
    if (open) scrollCheckedModelIntoList();
  }

  // 選んでいるモデルを、モデルの段の中だけで見える位置へ送る。
  // scrollIntoView は外側の枠（3 ペインの入れ物）までスクロールさせることがあるので使わない
  function scrollCheckedModelIntoList(): void {
    const list = effortMenu.querySelector<HTMLElement>(".effort-models");
    const checked = list?.querySelector<HTMLElement>('[aria-checked="true"]');
    if (!list || !checked) return;
    const top = checked.offsetTop - list.offsetTop;
    const bottom = top + checked.offsetHeight;
    if (top < list.scrollTop || bottom > list.scrollTop + list.clientHeight) {
      list.scrollTop = Math.max(0, top - (list.clientHeight - checked.offsetHeight) / 2);
    }
  }

  function applyModelsForHarness(
    harness: HarnessKind,
    models: AiModel[],
    savedForSession: SavedChatSelection | null,
    persist = false,
  ): void {
    modelsByHarness.set(harness, models);
    if (selectedHarness !== harness) {
      // 選んでいたハーネスにモデルが無かった（CLI が無いなど）なら、届いたこちらへ移る
      const current = selectedHarness ? modelsByHarness.get(selectedHarness) : undefined;
      if (!(current && current.length === 0 && models.length > 0)) {
        renderEffortMenu();
        return;
      }
      selectedHarness = harness;
      savedForSession = null;
      fetchHarnessCommands();
    }

    if (models.length === 0) {
      // 選んでいたハーネスが使えない（CLI が無いなど）ときは、モデルのあるハーネスへ移る
      const other = availableHarnesses().find(
        (h) => h !== harness && (modelsByHarness.get(h)?.length ?? 0) > 0,
      );
      if (other) {
        selectedHarness = other;
        applyModelsForHarness(other, modelsByHarness.get(other) ?? [], null);
        fetchHarnessCommands();
        return;
      }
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
    // 保存した effort がこのモデルで使えなければ、Pi と同じ規則で近い段へ寄せる
    const savedEffort =
      savedForSession &&
      savedForSession.harness === harness &&
      savedForSession.model === chosenModel.id
        ? savedForSession.effort
        : null;
    selectedEffort = clampEffort(chosenModel.efforts, savedEffort) ?? defaultEffortOf(chosenModel);

    if (persist) {
      persistCurrentSelection();
    }
    renderEffortMenu();
    syncComposerState();
  }

  /** このセッションのワークツリーで使えるハーネス側コマンドを取る（候補表示用） */
  function fetchHarnessCommands(): void {
    const sessionId = currentSessionId;
    const harness = selectedHarness;
    const key = sessionId ? commandsKey(sessionId, harness) : null;
    const reqSeq = ++commandsReqSeq;
    setHarnessCommands((key && commandsBySession.get(key)) || []);
    if (!sessionId || !key || !options.isConnected()) return;
    const payload: AiCommands = harness ? { sessionId, harness } : { sessionId };
    void transport
      .request<AiCommandsResponse>("ai.commands", payload)
      .then((res) => {
        if (disposed || reqSeq !== commandsReqSeq || sessionId !== currentSessionId) return;
        const list = res && Array.isArray(res.commands) ? res.commands : [];
        commandsBySession.set(key, list);
        setHarnessCommands(list);
      })
      .catch(() => {
        // 取れなければ前に取れた一覧のまま（無ければ空）
      });
  }

  /** ハーネス側コマンドを渡し、`/` を入力中なら候補を作り直す（届く前に打っていても出るように） */
  function setHarnessCommands(list: ReadonlyArray<AiCommand>): void {
    options.onHarnessSlashCommands?.(list);
    if (!isShellMode() && inputEl.value.trimStart().startsWith("/")) refreshSlashMenu();
  }

  /** 使えるハーネスすべてのモデルを取り直す（メニューにハーネスごとに並べる） */
  function fetchModels(savedForSession: SavedChatSelection | null, persist = false): void {
    fetchHarnessCommands();
    if (!options.isConnected()) return;
    for (const harness of availableHarnesses()) {
      const reqSeq = (modelsReqSeq.get(harness) ?? 0) + 1;
      modelsReqSeq.set(harness, reqSeq);
      const payload: AiModels = { harness };
      void transport
        .request<AiModelsResponse>("ai.models", payload)
        .then((res) => {
          if (disposed || reqSeq !== modelsReqSeq.get(harness)) return;
          const list = res && Array.isArray(res.models) ? res.models : [];
          applyModelsForHarness(harness, list, savedForSession, persist);
        })
        .catch(() => {
          if (disposed || reqSeq !== modelsReqSeq.get(harness)) return;
          applyModelsForHarness(harness, [], savedForSession, false);
        });
    }
  }

  function resolveInitialHarness(
    sessionId: string | null,
    repoHarness: HarnessKind | null,
  ): { harness: HarnessKind | null; saved: SavedChatSelection | null } {
    const harnesses = availableHarnesses();
    const saved = sessionId ? (readSavedSelections()[sessionId] ?? null) : null;
    // ハーネスはメニューでモデルと一緒に選ぶ。スレッドで選んだもの（ブラウザに保存）が先で、
    // 無ければリポジトリの既定のハーネス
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

    // 0. スラッシュコマンドの結果
    if (localNotice !== null) {
      const box = document.createElement("div");
      box.className = "chat-notice";
      box.setAttribute("role", "status");
      box.dataset.role = "chat-slash-notice";
      const textEl = document.createElement("span");
      textEl.className = "chat-notice-text";
      textEl.textContent = localNotice;
      box.appendChild(textEl);
      items.push(box);
    }

    // 0.5 画像を足せなかった理由
    if (attachError !== null) {
      const box = document.createElement("div");
      box.className = "chat-notice err";
      box.setAttribute("role", "alert");
      box.dataset.role = "chat-attach-error";
      const textEl = document.createElement("span");
      textEl.className = "chat-notice-text";
      textEl.textContent = msg(
        attachError === "tooMany"
          ? "chat.imageTooMany"
          : attachError === "tooLarge"
            ? "chat.imageTooLarge"
            : "chat.imageUnsupported",
      );
      box.appendChild(textEl);
      items.push(box);
    }

    // 1. 中断 / 失敗ステータスとエラー表示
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

  function isSlashMenuOpen(): boolean {
    return !slashMenuEl.hidden && slashItems.length > 0;
  }

  function hideSlashMenu(): void {
    slashItems = [];
    slashMenuEl.hidden = true;
    slashMenuEl.replaceChildren();
    inputEl.removeAttribute("aria-expanded");
    inputEl.removeAttribute("aria-controls");
    inputEl.removeAttribute("aria-activedescendant");
  }

  function syncSlashMenuSelection(): void {
    for (let i = 0; i < slashMenuEl.children.length; i += 1) {
      const el = slashMenuEl.children[i];
      if (el instanceof HTMLElement) {
        el.setAttribute("aria-selected", String(i === slashIndex));
      }
    }
    const selected = slashMenuEl.children[slashIndex];
    if (selected instanceof HTMLElement) {
      inputEl.setAttribute("aria-activedescendant", selected.id);
      try {
        selected.scrollIntoView?.({ block: "nearest" });
      } catch {
        // スクロールできなくても候補の選択自体はできる
      }
    }
  }

  /** 現在の入力から候補を作り直して表示する。候補が無ければ隠す */
  function refreshSlashMenu(resetIndex = false): void {
    if (resetIndex) slashIndex = 0;
    if (!options.getSlashSuggestions || slashSuppressed || isComposing || disposed) {
      hideSlashMenu();
      return;
    }
    const items = options.getSlashSuggestions(inputEl.value);
    if (items.length === 0) {
      hideSlashMenu();
      return;
    }
    slashItems = items;
    slashIndex = Math.min(Math.max(0, slashIndex), items.length - 1);
    const buttons = items.map((item, i) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "slash-item";
      btn.id = `chat-slash-item-${i}`;
      btn.dataset.role = "chat-slash-item";
      btn.dataset.index = String(i);
      btn.setAttribute("role", "option");
      btn.setAttribute("aria-selected", String(i === slashIndex));
      const nameEl = document.createElement("span");
      nameEl.className = "slash-item-name";
      nameEl.textContent = item.label;
      btn.appendChild(nameEl);
      if (item.detail) {
        const detailEl = document.createElement("span");
        detailEl.className = "slash-item-detail";
        detailEl.textContent = item.detail;
        btn.appendChild(detailEl);
      }
      return btn;
    });
    slashMenuEl.replaceChildren(...buttons);
    slashMenuEl.hidden = false;
    inputEl.setAttribute("aria-expanded", "true");
    inputEl.setAttribute("aria-controls", slashMenuEl.id);
    syncSlashMenuSelection();
  }

  function applySlashSuggestion(item: SlashSuggestion): void {
    inputEl.value = item.insertText;
    slashSuppressed = false;
    inputEl.focus();
    try {
      inputEl.setSelectionRange(item.insertText.length, item.insertText.length);
    } catch {
      // キャレット位置が合わなくても入力自体は反映されている
    }
    syncComposerState();
    refreshSlashMenu(true);
  }

  function canRewindAction(): boolean {
    if (!options.isConnected()) return false;
    if (activeRun !== null) return false;
    if (!currentSessionId) return false;
    if (!getSelection()) return false;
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

  /** 要約を押せないわけ（押せるなら null）。docs/design/01_requirements.md「会話の要約」 */
  function compactBlockReason(): Key | null {
    if (!options.isConnected()) return "chat.compactOffline";
    if (activeRun !== null || isShellAbortActive()) return "chat.compactBusy";
    if (!currentSessionId || !getSelection()) return "chat.compactTitle";
    // 選んでいるハーネスとの会話があるか。Web はハーネス側の会話 ID を持たないので、
    // そのハーネスの AI の返答が履歴にあるかで見る
    const hasConversation = options
      .getHistoryMessages()
      .some((m) => m.role === "assistant" && m.kind === "chat" && m.harness === selectedHarness);
    if (!hasConversation) return "chat.compactNoConversation";
    return null;
  }

  function syncCompactBtn(): void {
    if (!compactBtn) return;
    const reason = compactBlockReason();
    compactBtn.disabled = reason !== null || isShellMode();
    const title = msg(reason ?? "chat.compactTitle");
    compactBtn.title = title;
    compactBtn.setAttribute("aria-label", title);
    if (compactLabelEl) compactLabelEl.textContent = msg("chat.compact");
  }

  /** 表示中のスレッドで動いている要約があるか（再接続で取り戻した実行の見た目を決める） */
  function hasRunningCompact(): boolean {
    return options
      .getHistoryMessages()
      .some((m) => m.kind === "compact" && m.role === "assistant" && m.status === "running");
  }

  function syncTrayLabels(): void {
    tray.setLabels({ remove: msg("chat.imageRemove"), image: imageLabel });
  }

  function canSubmitText(text: string): boolean {
    if (!options.isConnected()) return false;
    if (isComposing) return false;
    if (activeRun !== null) return false;
    if (!currentSessionId) return false;
    if (text.startsWith("!")) return false;
    if (text.trim().length === 0 && tray.count() === 0) return false;
    if (!getSelection()) return false;
    return true;
  }

  function syncComposerState(): void {
    publishRunningSessions();
    syncCompactBtn();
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
    sendBtn.replaceChildren(iconSendArrow());

    if (shell) {
      sendBtn.disabled =
        inputEl.value.slice(1).trim().length === 0 || !currentSessionId || !options.isConnected();
    } else {
      // スラッシュコマンドは接続中・セッション選択中でもなくても実行できる
      const slashLike =
        !!options.onSlashCommand && inputEl.value.trimStart().startsWith("/");
      sendBtn.disabled = !slashLike && !canSubmitText(inputEl.value);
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
    compact = false,
    imageCount = 0,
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
        fillUserBubble(userBubbleEl, bubble, userText, imageLabel, imageCount);
        userBubbleEl.appendChild(bubble);
        inner.appendChild(userBubbleEl);
      }

      cardEl = document.createElement("div");
      cardEl.className = "msg-ai";
      cardEl.dataset.chatLive = "1";
      cardEl.dataset.sessionId = sessionId;
      cardEl.dataset.runId = runId ?? "";
      if (compact) cardEl.dataset.compact = "1";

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
      thinkLabelEl.textContent = msg(compact ? "chat.compactRunning" : "chat.thinking");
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
      compact,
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
          setMarkdown(lastBeforeThinking, markdownSource(lastBeforeThinking) + part.text, { mermaid: true });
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
        // 直前の作業の行が同じパスの edit なら、カードだけにする（履歴の描き方とそろえる）
        const prev = run.thinkingEl.previousElementSibling as HTMLElement | null;
        if (
          prev?.dataset.partKind === "tool" &&
          isToolSupersededByEdit(
            { kind: "tool", toolId: prev.dataset.toolId ?? "", name: prev.dataset.toolName ?? "", summary: prev.dataset.toolSummary ?? "", state: (prev.dataset.toolState ?? "running") as ToolState },
            part,
          )
        ) {
          prev.remove();
        }
        const el = buildPartElement(part, renderOpts);
        run.cardEl.insertBefore(el, run.thinkingEl);
      }

      const elapsedMs = nowFn() - startMs;
      run.cardEl.dataset.lastChunkMs = String(Math.max(0, Math.round(elapsedMs)));
    } finally {
      isMutatingThread = false;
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
    localNotice = null;
    attachError = null;

    if (rewindFromSeq === null && inputEl.value.trim() === trimmed) {
      inputEl.value = "";
    }
    // 画像は通常の送信でだけ添える（編集・再送信は本文の画像の行で送り直す）
    const images = rewindFromSeq === null ? tray.images() : [];
    if (rewindFromSeq === null) tray.clear();

    notifier.requestPermissionIfNeeded();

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
      false,
      images.length,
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
            ...(images.length > 0 ? { images } : {}),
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

        markRunStarted(run, res.runId);

        if (run.rewindFromSeq !== null && activeRun === run) {
          options.reloadHistory();
        }
      })
      .catch((err) => failRunStart(run, err));

    return true;
  }

  /** 実行の受け付け（runId）が届いた */
  function markRunStarted(run: LiveChatRun, runId: string): void {
    run.runId = runId;
    run.cardEl.dataset.runId = runId;
    notifier.track(runId);
    renderNotices();

    if (run.abortPending) {
      run.abortPending = false;
      sendAbortRequest(run);
    } else {
      syncComposerState();
    }
  }

  /** 実行を始められなかった。ライブカードを消し、巻き戻しで隠したものを戻してエラーを出す */
  function failRunStart(run: LiveChatRun, err: unknown): void {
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
    runOutcome = { status: "failed", error: errBody };
    renderNotices();
    syncComposerState();
  }

  /** 入力欄の「要約」ボタン。そのスレッドの Pi の会話を要約する（chat.compact） */
  function submitCompact(): boolean {
    if (isShellMode() || compactBlockReason() !== null) return false;
    const selection = getSelection();
    if (!selection || !currentSessionId) return false;
    const sessionId = currentSessionId;

    if (editingState) {
      cancelEdit();
    }
    runOutcome = null;
    truncatedNotice = false;
    localNotice = null;
    notifier.requestPermissionIfNeeded();

    const run = createLiveRun(sessionId, null, selection.harness, null, null, [], true);
    activeRun = run;
    renderNotices();
    syncComposerState();

    const payload: ChatCompact = {
      sessionId,
      harness: selection.harness,
      model: selection.model,
      effort: selection.effort,
      instructions: null,
    };
    void transport
      .request<ChatCompactResponse>("chat.compact", payload)
      .then((res) => {
        if (disposed) return;
        if (!isTrackedRun(run)) return;
        markRunStarted(run, res.runId);
      })
      .catch((err) => failRunStart(run, err));
    return true;
  }

  /** `/new`・`/resume` は AI に送らず、ホストの会話状態だけを変える。 */
  function submitLocalSessionCommand(name: "/new" | "/resume"): boolean {
    const sessionId = currentSessionId;
    const selection = getSelection();
    if (
      localCommandPending ||
      activeRun !== null ||
      !sessionId ||
      !options.isConnected() ||
      (name === "/resume" && !selection)
    ) {
      return false;
    }
    localCommandPending = true;
    runOutcome = null;
    truncatedNotice = false;
    localNotice = null;
    if (inputEl.value.trim() === name) inputEl.value = "";
    renderNotices();
    syncComposerState();

    const request =
      name === "/new"
        ? transport.request("chat.new", { sessionId } satisfies ChatNew)
        : transport.request("chat.resume", {
            sessionId,
            harness: selection!.harness,
          } satisfies ChatResume);
    void request
      .then(() => {
        if (disposed || sessionId !== currentSessionId) return;
        if (name === "/new") options.reloadHistory();
      })
      .catch((err) => {
        if (disposed || sessionId !== currentSessionId) return;
        runOutcome = { status: "failed", error: extractErrorBody(err) };
      })
      .finally(() => {
        localCommandPending = false;
        if (disposed) return;
        renderNotices();
        syncComposerState();
      });
    return true;
  }

  function submit(text: string): boolean {
    const sent = submitInner(text);
    // 送ったら会話の一番下へ移し、以後の出力にも付いていく（描画が済んでから）
    if (sent) {
      followBottom = true;
      requestAnimationFrame(scrollThreadToBottom);
    }
    return sent;
  }

  function submitInner(text: string): boolean {
    slashSuppressed = true;
    hideSlashMenu();
    const localCommand = text.trim().toLowerCase();
    if (localCommand === "/new" || localCommand === "/resume") {
      return submitLocalSessionCommand(localCommand);
    }
    // `/` 始まりはホストへ送らず、ローカルのスラッシュコマンドとして処理する
    if (options.onSlashCommand && text.trimStart().startsWith("/")) {
      const message = options.onSlashCommand(text);
      if (message !== null) {
        localNotice = message;
        if (inputEl.value.trim() === text.trim()) {
          inputEl.value = "";
        }
        renderNotices();
        syncComposerState();
        return true;
      }
    }
    return submitChatRequest(text, null);
  }

  function restoreActiveRunForCurrentSession(): void {
    if (!currentSessionId || activeRun !== null) return;
    const remote = remoteActiveRunsBySession.get(currentSessionId);
    if (!remote || remote.kind !== "chat") return;

    const run = createLiveRun(remote.sessionId, remote.runId, selectedHarness, null, null, [], hasRunningCompact());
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
    notifier.retainOnly(activeChatRunIds);
    restoreActiveRunForCurrentSession();
    publishRunningSessions();
  }

  function handleEnvelope(env: Envelope): void {
    if (disposed) return;

    if (env.type === "conn.welcome" && isConnWelcomeData(env.data)) {
      capabilities = env.data.capabilities.slice();
      syncActiveRunsList(env.data.activeRuns);

      if (!selectedHarness || (capabilities.length > 0 && !capabilities.includes(selectedHarness))) {
        const resolved = resolveInitialHarness(currentSessionId, currentRepoHarness);
        selectedHarness = resolved.harness;
        fetchModels(resolved.saved);
      } else if (availableHarnesses().some((h) => !modelsByHarness.has(h))) {
        const saved = currentSessionId ? (readSavedSelections()[currentSessionId] ?? null) : null;
        fetchModels(saved);
      }

      renderEffortMenu();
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
        run = createLiveRun(chunk.sessionId, chunk.runId, selectedHarness, null, null, [], hasRunningCompact());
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
      publishRunningSessions();

      // 通知判定（notifiableRunIds から消す前に判定する）
      notifier.notifyDone(done);
      notifier.untrack(done.runId);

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
          runOutcome = { status: "failed", error: done.error };
        } else {
          runOutcome = null;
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
          copyBtn.appendChild(iconCopy());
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
          editBtn.appendChild(iconEdit());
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
          resendBtn.appendChild(iconResend());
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
      enhanceAiMessages(copyLabel);
      applyHttpFeatureGuard(threadEl, currentPlainHttp(), lang);
    } finally {
      isMutatingThread = false;
    }
  }

  /** 履歴の AI の返答（本文があるもの）の下にコピーボタンを付ける。実行中のライブカードには付けない */
  function enhanceAiMessages(copyLabel: string): void {
    for (const card of Array.from(threadEl.querySelectorAll<HTMLElement>(".msg-ai[data-seq]"))) {
      if (card.dataset.kind !== "chat") continue;
      if (!card.querySelector(':scope > [data-part-kind="text"]')) continue;
      let copyBtn = card.querySelector<HTMLButtonElement>(':scope > .msg-actions > button[data-action="copy"]');
      if (!copyBtn) {
        const actions = document.createElement("div");
        actions.className = "msg-actions";
        copyBtn = document.createElement("button");
        copyBtn.type = "button";
        copyBtn.className = "msg-action";
        copyBtn.dataset.action = "copy";
        copyBtn.appendChild(iconCopy());
        const feedback = document.createElement("span");
        feedback.className = "msg-copy-feedback";
        feedback.setAttribute("role", "status");
        feedback.setAttribute("aria-live", "polite");
        feedback.hidden = true;
        actions.append(copyBtn, feedback);
        card.appendChild(actions);
      }
      if (!copyBtn.classList.contains("done")) {
        copyBtn.title = copyLabel;
        copyBtn.setAttribute("aria-label", copyLabel);
      }
    }
  }

  /** コピーする文字列。AI の返答は本文だけ（作業の行・ファイルのカードは含めない） */
  function copyTextOf(wrap: HTMLElement | null): string {
    if (!wrap) return "";
    if (wrap.classList.contains("msg-ai")) {
      return Array.from(wrap.querySelectorAll<HTMLElement>(':scope > [data-part-kind="text"]'))
        .map((el) => markdownSource(el))
        .join("\n\n");
    }
    return userContentOf(wrap);
  }

  function startEdit(wrap: HTMLElement): void {
    const seq = parsePositiveSeq(wrap.dataset.seq);
    if (seq === null || !currentSessionId || !canRewindAction()) return;

    if (editingState) {
      if (editingState.wrapEl === wrap) return;
      cancelEdit();
    }

    const originalText = userContentOf(wrap);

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
      fillUserBubble(prev.wrapEl, bubble, prev.originalText, imageLabel);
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
    const text = userContentOf(wrap);
    if (!canRewindSend(text)) return;
    submitChatRequest(text, seq);
  }

  async function handleCopyClick(btn: HTMLButtonElement): Promise<void> {
    if (btn.disabled || currentPlainHttp()) return;
    const wrap = btn.closest<HTMLElement>(".msg-user-wrap, .msg-ai");
    const text = copyTextOf(wrap);
    const feedback = btn.parentElement?.querySelector<HTMLElement>(".msg-copy-feedback") ?? null;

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
      btn.replaceChildren(iconCheck());
      if (feedback) {
        feedback.textContent = copiedLabel;
        feedback.hidden = false;
      }

      const timer = setTimeout(() => {
        copyTimers.delete(timer);
        if (disposed) return;
        const copyLabel = msg("chat.copy");
        btn.classList.remove("done");
        btn.replaceChildren(iconCopy());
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

  // 一番下を見ている間は、出力が増えるたびに一番下へ付いていく。上へ戻したらやめる
  const FOLLOW_THRESHOLD_PX = 40;
  let followBottom = true;
  function scrollThreadToBottom(): void {
    threadEl.scrollTop = threadEl.scrollHeight;
  }
  // スマホで 1 画面より上へ戻っているときだけ出す「最新へ」ボタン（見た目は mobile-content.css。デスクトップでは隠れる）
  const jumpLatestEl = document.createElement("button");
  jumpLatestEl.type = "button";
  jumpLatestEl.className = "jump-latest";
  jumpLatestEl.dataset.role = "chat-jump-latest";
  jumpLatestEl.hidden = true;
  jumpLatestEl.appendChild(iconChevDown());
  (composerEl.parentElement ?? composerEl).appendChild(jumpLatestEl);
  jumpLatestEl.addEventListener(
    "click",
    () => {
      const reduce = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
      threadEl.scrollTo({ top: threadEl.scrollHeight, behavior: reduce ? "auto" : "smooth" });
    },
    { signal },
  );
  function syncJumpLatest(): void {
    const away = threadEl.scrollHeight - threadEl.scrollTop - threadEl.clientHeight;
    const show = away > threadEl.clientHeight;
    if (show) jumpLatestEl.setAttribute("aria-label", msg("chat.jumpLatest"));
    jumpLatestEl.hidden = !show;
  }
  threadEl.addEventListener(
    "scroll",
    () => {
      followBottom =
        threadEl.scrollHeight - threadEl.scrollTop - threadEl.clientHeight <= FOLLOW_THRESHOLD_PX;
      syncJumpLatest();
    },
    { passive: true, signal },
  );
  let followFrame = 0;
  function followIfNeeded(): void {
    if (disposed || !followBottom || followFrame) return;
    followFrame = requestAnimationFrame(() => {
      followFrame = 0;
      if (!disposed && followBottom) scrollThreadToBottom();
    });
  }
  const followObserver = new MutationObserver(followIfNeeded);
  followObserver.observe(threadEl, { childList: true, subtree: true, characterData: true });
  // 図（img）が読み込まれて高さが変わったときも付いていく
  threadEl.addEventListener("load", followIfNeeded, { capture: true, signal });

  const threadObserver = new MutationObserver(() => {
    if (disposed || isMutatingThread) return;
    if (editingState && !threadEl.contains(editingState.wrapEl)) {
      editingState = null;
    }
    ensureActiveRunRemounted();
    enhanceUserMessages();
    renderNotices();
    syncCompactBtn();
  });
  threadObserver.observe(threadEl, { childList: true, subtree: true });

  // ---------- DOM イベント ----------
  inputEl.addEventListener(
    "compositionstart",
    () => {
      isComposing = true;
      hideSlashMenu();
    },
    { signal },
  );
  inputEl.addEventListener(
    "compositionend",
    () => {
      isComposing = false;
      syncComposerState();
      refreshSlashMenu(true);
    },
    { signal },
  );
  inputEl.addEventListener(
    "input",
    () => {
      slashSuppressed = false;
      syncComposerState();
      refreshSlashMenu(true);
    },
    { signal },
  );
  inputEl.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      if (isComposing || e.isComposing || e.keyCode === 229) return;
      // 候補が出ている間は ↑↓・Tab・Esc と、補完してからの Enter を候補操作に使う
      if (isSlashMenuOpen()) {
        if (e.key === "ArrowDown" || e.key === "ArrowUp") {
          e.preventDefault();
          e.stopImmediatePropagation();
          const delta = e.key === "ArrowDown" ? 1 : -1;
          slashIndex = (slashIndex + delta + slashItems.length) % slashItems.length;
          syncSlashMenuSelection();
          return;
        }
        if (e.key === "Escape") {
          e.preventDefault();
          e.stopImmediatePropagation();
          slashSuppressed = true;
          hideSlashMenu();
          return;
        }
        const selected = slashItems[slashIndex];
        if (selected && e.key === "Tab") {
          e.preventDefault();
          e.stopImmediatePropagation();
          applySlashSuggestion(selected);
          return;
        }
        // Enter: 入力が候補と一致していれば送信に進み、途中ならまず補完する
        if (selected && e.key === "Enter" && selected.insertText !== inputEl.value.trim()) {
          e.preventDefault();
          e.stopImmediatePropagation();
          applySlashSuggestion(selected);
          return;
        }
      }
      if (!shouldSendFn(e)) return;
      if (isShellMode()) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      submit(inputEl.value);
    },
    { capture: true, signal },
  );

  async function addImages(files: ReadonlyArray<File>): Promise<void> {
    if (files.length === 0) return;
    const err = await tray.add(files);
    if (disposed) return;
    attachError = err;
    renderNotices();
  }

  inputEl.addEventListener(
    "paste",
    (e: ClipboardEvent) => {
      if (isShellMode()) return;
      const files = imageFilesOf(e.clipboardData);
      if (files.length === 0) return;
      // 画像の貼り付けは文字として入れない
      e.preventDefault();
      void addImages(files);
    },
    { signal },
  );
  composerEl.addEventListener(
    "dragover",
    (e: DragEvent) => {
      if (isShellMode() || !e.dataTransfer?.types.includes("Files")) return;
      e.preventDefault();
      e.dataTransfer.dropEffect = "copy";
      composerEl.classList.add("drag-over");
    },
    { signal },
  );
  composerEl.addEventListener(
    "dragleave",
    (e: DragEvent) => {
      if (e.relatedTarget instanceof Node && composerEl.contains(e.relatedTarget)) return;
      composerEl.classList.remove("drag-over");
    },
    { signal },
  );
  composerEl.addEventListener(
    "drop",
    (e: DragEvent) => {
      composerEl.classList.remove("drag-over");
      if (isShellMode()) return;
      const files = imageFilesOf(e.dataTransfer);
      if (files.length === 0) return;
      e.preventDefault();
      void addImages(files);
    },
    { signal },
  );
  attachBtn?.addEventListener(
    "click",
    (e: MouseEvent) => {
      e.preventDefault();
      if (isShellMode()) return;
      fileInputEl.click();
    },
    { signal },
  );
  fileInputEl.addEventListener(
    "change",
    () => {
      const files = Array.from(fileInputEl.files ?? []);
      // 同じファイルを続けて選んでも change が届くよう空にする
      fileInputEl.value = "";
      void addImages(files);
    },
    { signal },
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

  slashMenuEl.addEventListener(
    "mouseover",
    (e: MouseEvent) => {
      const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>(
        "button[data-index]",
      );
      if (!btn) return;
      const idx = Number(btn.dataset.index);
      if (Number.isInteger(idx) && idx !== slashIndex) {
        slashIndex = idx;
        syncSlashMenuSelection();
      }
    },
    { signal },
  );
  slashMenuEl.addEventListener(
    "mousedown",
    (e: MouseEvent) => {
      const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>(
        "button[data-index]",
      );
      if (!btn) return;
      e.preventDefault();
      const item = slashItems[Number(btn.dataset.index)];
      if (item) applySlashSuggestion(item);
    },
    { signal },
  );

  compactBtn?.addEventListener(
    "click",
    () => {
      submitCompact();
    },
    { signal },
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

      const modelBtn = target.closest<HTMLButtonElement>("[data-model]");
      if (modelBtn?.dataset.model) {
        const nextModelId = modelBtn.dataset.model;
        const nextHarness = isHarnessKind(modelBtn.dataset.harness)
          ? modelBtn.dataset.harness
          : selectedHarness;
        if (nextModelId !== selectedModel || nextHarness !== selectedHarness) {
          const harnessChanged = nextHarness !== selectedHarness;
          selectedHarness = nextHarness;
          selectedModel = nextModelId;
          const mObj = findSelectedModelObj();
          if (!mObj || mObj.efforts.length === 0) {
            selectedEffort = null;
          } else {
            // Pi と同じ規則：いまの effort がこのモデルでも使えれば維持し、使えなければ近い段へ寄せる
            selectedEffort = clampEffort(mObj.efforts, selectedEffort) ?? defaultEffortOf(mObj);
          }
          persistCurrentSelection();
          renderEffortMenu();
          syncComposerState();
          // スラッシュコマンドの候補はハーネスごとに違う
          if (harnessChanged) fetchHarnessCommands();
        }
        return;
      }

      const effortItem = target.closest<HTMLButtonElement>("[data-effort]");
      if (effortItem?.dataset.effort) {
        // ドラッグで離した直後の click は捨てる
        if (suppressEffortClick) {
          suppressEffortClick = false;
          return;
        }
        selectEffort(effortItem.dataset.effort);
      }
    },
    { signal },
  );

  // スライダーの上で ← →（Home / End も）で段を切り替える
  effortMenu.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-effort]");
      if (!btn) return;
      const m = findSelectedModelObj();
      if (!m || m.efforts.length === 0) return;
      const cur = Math.max(0, m.efforts.indexOf(selectedEffort ?? ""));
      let nextIdx: number | null = null;
      if (e.key === "ArrowRight") nextIdx = Math.min(m.efforts.length - 1, cur + 1);
      else if (e.key === "ArrowLeft") nextIdx = Math.max(0, cur - 1);
      else if (e.key === "Home") nextIdx = 0;
      else if (e.key === "End") nextIdx = m.efforts.length - 1;
      if (nextIdx === null) return;
      e.preventDefault();
      const next = m.efforts[nextIdx];
      if (!next) return;
      selectEffort(next);
      Array.from(effortMenu.querySelectorAll<HTMLButtonElement>("[data-effort]")).find(
        (b) => b.dataset.effort === next,
      )?.focus();
    },
    { signal },
  );

  // 開いた直後はフォーカスがボタンにあるので、メニューの中だけでなく文書全体で Esc を拾う
  document.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      if (e.key !== "Escape" || effortMenu.hidden) return;
      e.stopPropagation();
      setEffortMenuOpen(false);
      effortBtn.focus();
    },
    { capture: true, signal },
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
    localNotice = null;
    attachError = null;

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

    // 前のスレッドで選んでいたモデルを引き継がないよう、届いている一覧で選び直す
    for (const [h, models] of modelsByHarness) {
      if (h === selectedHarness) applyModelsForHarness(h, models, resolved.saved);
    }
    renderEffortMenu();
    fetchModels(resolved.saved);
    restoreActiveRunForCurrentSession();
    renderNotices();
    syncComposerState();
  }

  for (const r of options.getActiveRuns()) {
    if (r.kind === "chat") {
      remoteActiveRunsBySession.set(r.sessionId, r);
    }
  }
  syncTrayLabels();
  initForSession(currentSessionId, currentRepoHarness);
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
        activeRun.thinkLabelEl.textContent = msg(activeRun.compact ? "chat.compactRunning" : "chat.thinking");
        const dots = document.createElement("span");
        dots.className = "think-dots";
        dots.setAttribute("aria-hidden", "true");
        activeRun.thinkLabelEl.appendChild(dots);
      }
      renderEffortMenu();
      syncTrayLabels();
      renderNotices();
      syncComposerState();
      refreshSlashMenu();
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
    reloadModels() {
      if (disposed) return;
      modelsByHarness.clear();
      const saved = currentSessionId ? (readSavedSelections()[currentSessionId] ?? null) : null;
      fetchModels(saved);
    },
    destroy() {
      if (disposed) return;
      disposed = true;
      ac.abort();
      unsubMessage();
      threadObserver.disconnect();
      followObserver.disconnect();
      if (followFrame) cancelAnimationFrame(followFrame);
      for (const timer of copyTimers) {
        clearTimeout(timer);
      }
      copyTimers.clear();
      noticesEl.remove();
      slashMenuEl.remove();
      jumpLatestEl.remove();
    },
  };
}
