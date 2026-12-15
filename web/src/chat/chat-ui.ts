import { applyHttpFeatureGuard } from "../conn";
import { setRunningSessions } from "../core/running-sessions";
import {
  defaultShouldSend,
  extractErrorBody,
  formatHarnessName,
  iconSendArrow,
  type Key,
  type Lang,
  fillUserBubble,
  t,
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
  HarnessKind,
  HistMessage,
  Part,
} from "../protocol.gen";
import {
  clampEffort,
  defaultEffortOf,
  formatEffortLabel,
  renderModelMenu,
  scrollCheckedModelIntoList,
} from "./effort";
import {
  isChatChunkData,
  isChatDoneData,
  isConnWelcomeData,
  parsePositiveSeq,
} from "./guards";
import {
  appendLiveRun,
  applyChunkPart,
  collectElementsFromSeq,
  type LiveChatRun,
  type LiveRunInit,
  setThinkingLabel,
} from "./live-run";
import { buildEditBox, copyMessage, decorateAiMessages, decorateUserMessage } from "./message-actions";
import { renderNotices as renderNoticesInto, type RunOutcome } from "./notices";
import { createRunNotifier } from "./notifier";
import { createSlashMenu, type SlashSuggestion } from "./slash-menu";
import {
  isHarnessKind,
  readSavedSelections,
  type SavedChatSelection,
  writeSavedSelection,
} from "./storage";
import { createThreadFollower } from "./thread-follow";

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

export type { SlashSuggestion } from "./slash-menu";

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

interface EditingState {
  sessionId: string;
  seq: number;
  wrapEl: HTMLElement;
  originalText: string;
  textareaEl: HTMLTextAreaElement;
  cancelBtn: HTMLButtonElement;
  saveBtn: HTMLButtonElement;
}

const ALL_HARNESSES: ReadonlyArray<HarnessKind> = ["pi", "claude-code", "antigravity"];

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
  const copyContext = {
    msg: (key: Key): string => msg(key),
    isPlainHttp: (): boolean => currentPlainHttp(),
    isDisposed: (): boolean => disposed,
    timers: copyTimers,
  };

  // コンポーザー上部の案内・状態表示コンテナ
  const noticesEl = document.createElement("div");
  noticesEl.className = "chat-notices";
  noticesEl.dataset.role = "chat-notices";
  noticesEl.hidden = true;
  composerEl.insertBefore(noticesEl, composerEl.firstChild);

  // スラッシュコマンドの候補（入力欄の上に浮く）
  const slashMenu = createSlashMenu({
    inputEl,
    composerEl,
    signal,
    getSuggestions: options.getSlashSuggestions,
    canShow: () => !isComposing && !disposed,
    onApplied: () => syncComposerState(),
  });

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
    renderModelMenu(
      effortMenu,
      {
        lang: currentLang(),
        msg,
        harnesses: availableHarnesses(),
        modelsByHarness,
        selectedHarness,
        selectedModel,
        selectedEffort,
        model: findSelectedModelObj(),
      },
      {
        onDragStart() {
          suppressEffortClick = false;
        },
        onDragPreview(level) {
          selectedEffort = level;
        },
        onDragEnd() {
          persistCurrentSelection();
          renderEffortMenu();
          // このあと来る click はドラッグのものなので捨てる（来なかったときは時間で戻す）
          suppressEffortClick = true;
          setTimeout(() => {
            suppressEffortClick = false;
          }, 0);
        },
      },
    );
    renderEffortSummary();
  }

  function setEffortMenuOpen(open: boolean): void {
    effortMenu.hidden = !open;
    effortBtn.setAttribute("aria-expanded", String(open));
    if (open) scrollCheckedModelIntoList(effortMenu);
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
    if (!isShellMode() && inputEl.value.trimStart().startsWith("/")) slashMenu.refresh();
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
    renderNoticesInto(
      noticesEl,
      { localNotice, attachError, runOutcome, truncated: truncatedNotice },
      msg,
    );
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

  function createLiveRun(init: LiveRunInit): LiveChatRun {
    isMutatingThread = true;
    let run: LiveChatRun;
    try {
      run = appendLiveRun(ensureThreadInner(), init, msg, imageLabel);
    } finally {
      isMutatingThread = false;
    }
    enhanceUserMessages();
    return run;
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

  function applyChunk(run: LiveChatRun, part: Part): void {
    const startMs = nowFn();
    isMutatingThread = true;
    try {
      applyChunkPart(run, part, { msg, onOpenFile: options.onOpenFile });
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
      pendingRewindEls = collectElementsFromSeq(threadEl, rewindFromSeq);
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

    const run = createLiveRun({
      sessionId,
      runId: null,
      harness: selection.harness,
      userText: trimmed,
      rewindFromSeq,
      pendingRewindEls,
      imageCount: images.length,
    });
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

    const run = createLiveRun({ sessionId, runId: null, harness: selection.harness, userText: null, compact: true });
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
    if (sent) follower.followFromNow();
    return sent;
  }

  function submitInner(text: string): boolean {
    slashMenu.suppress();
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

    const run = createLiveRun({
      sessionId: remote.sessionId,
      runId: remote.runId,
      harness: selectedHarness,
      userText: null,
      compact: hasRunningCompact(),
    });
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
        if (parked && parked.runId === chunk.runId) applyChunk(parked, chunk.part);
        return;
      }

      let run = activeRun && activeRun.runId === chunk.runId ? activeRun : null;
      if (!run && activeRun === null) {
        run = createLiveRun({
          sessionId: chunk.sessionId,
          runId: chunk.runId,
          harness: selectedHarness,
          userText: null,
          compact: hasRunningCompact(),
        });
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
      applyChunk(run, chunk.part);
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
    const labels = { copy: msg("chat.copy"), edit: msg("chat.edit"), resend: msg("chat.resend") };
    const canActBase = canRewindAction();
    const wraps = threadEl.querySelectorAll<HTMLElement>(".msg-user-wrap");

    isMutatingThread = true;
    try {
      for (const wrap of Array.from(wraps)) {
        if (editingState && editingState.wrapEl === wrap) {
          editingState.textareaEl.setAttribute("aria-label", labels.edit);
          editingState.cancelBtn.textContent = msg("chat.cancel");
          editingState.saveBtn.textContent = msg("chat.send");
          editingState.saveBtn.disabled = !canRewindSend(editingState.textareaEl.value);
          continue;
        }
        const seq = parsePositiveSeq(wrap.dataset.seq);
        const canAct = seq !== null && wrap.dataset.chatLiveUser !== "1" && canActBase;
        decorateUserMessage(wrap, labels, canAct);
      }
      decorateAiMessages(threadEl, labels.copy);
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

    const originalText = userContentOf(wrap);
    const { editBox, textareaEl, cancelBtn, saveBtn } = buildEditBox(seq, originalText, msg);
    saveBtn.disabled = !canRewindSend(originalText);
    textareaEl.addEventListener(
      "input",
      () => {
        saveBtn.disabled = !canRewindSend(textareaEl.value);
      },
      { signal },
    );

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

  const follower = createThreadFollower({
    threadEl,
    composerEl,
    signal,
    jumpLabel: () => msg("chat.jumpLatest"),
  });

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
      slashMenu.hide();
    },
    { signal },
  );
  inputEl.addEventListener(
    "compositionend",
    () => {
      isComposing = false;
      syncComposerState();
      slashMenu.refresh(true);
    },
    { signal },
  );
  inputEl.addEventListener(
    "input",
    () => {
      slashMenu.unsuppress();
      syncComposerState();
      slashMenu.refresh(true);
    },
    { signal },
  );
  inputEl.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      if (isComposing || e.isComposing || e.keyCode === 229) return;
      if (slashMenu.handleKeydown(e)) return;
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
        void copyMessage(actionBtn, copyContext);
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
      if (activeRun) setThinkingLabel(activeRun, msg);
      renderEffortMenu();
      syncTrayLabels();
      renderNotices();
      syncComposerState();
      slashMenu.refresh();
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
      follower.destroy();
      for (const timer of copyTimers) {
        clearTimeout(timer);
      }
      copyTimers.clear();
      noticesEl.remove();
      slashMenu.destroy();
    },
  };
}
