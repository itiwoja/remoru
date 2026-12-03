import { t, type Lang } from "./i18n";
import { errorMessageKey, setErrorText } from "./render-message";
import type {
  Envelope,
  ShellAbort,
  ShellChunk,
  ShellExec,
  ShellExecResponse,
  ShellExit,
} from "./protocol.gen";

export const DEFAULT_MAX_OUTPUT_BYTES = 10 * 1024 * 1024;

export interface ShellTransport {
  send(type: string, data: unknown): string | null;
  onMessage(listener: (env: Envelope) => void): () => void;
}

export interface ShellUiOptions {
  transport: ShellTransport;
  lang?: Lang;
  getLang?: () => Lang;
  shouldSend?: (e: KeyboardEvent) => boolean;
  sessionId?: string | null;
  cwd?: string;
  maxOutputBytes?: number;
  threadEl?: HTMLElement;
  composerEl?: HTMLElement;
  inputEl?: HTMLTextAreaElement;
  sendBtn?: HTMLButtonElement;
  effortEl?: HTMLElement;
  shellBadgeLabelEl?: HTMLElement | null;
  shellWhereEl?: HTMLElement | null;
}

export interface TrackedShellRun {
  reqId: string | null;
  runId: string | null;
  sessionId: string;
  command: string;
  cardEl: HTMLElement;
}

export interface ShellUiController {
  setSession: (sessionId: string | null, cwd?: string) => void;
  setLang: (lang: Lang) => void;
  isShellMode: () => boolean;
  getActiveRunId: () => string | null;
  getTrackedRunCount: () => number;
  getTrackedRuns?: () => TrackedShellRun[];
  submitCommand: (command: string) => boolean;
  abortActive: () => boolean;
  handleEnvelope: (env: Envelope) => void;
  destroy: () => void;
}

interface OutputChunkNode {
  node: Text;
  bytes: number;
}

interface ShellRunView {
  reqId: string | null;
  runId: string | null;
  sessionId: string;
  command: string;
  cwd: string;
  abortPending: boolean;
  cardEl: HTMLElement;
  statusEl: HTMLElement;
  outEl: HTMLPreElement | null;
  truncatedEl: HTMLElement | null;
  chunks: OutputChunkNode[];
  chunkHead: number;
  outputBytes: number;
  truncated: boolean;
}

const SVG_NS = "http://www.w3.org/2000/svg";

function utf8ByteLengthOfCodePoint(cp: number): number {
  if (cp <= 0x7f) return 1;
  if (cp <= 0x7ff) return 2;
  if (cp <= 0xffff) return 3;
  return 4;
}

function utf8ByteLength(text: string): number {
  let bytes = 0;
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    if (code >= 0xd800 && code <= 0xdbff && i + 1 < text.length) {
      const lo = text.charCodeAt(i + 1);
      if (lo >= 0xdc00 && lo <= 0xdfff) {
        bytes += 4;
        i += 1;
        continue;
      }
    }
    bytes += utf8ByteLengthOfCodePoint(code);
  }
  return bytes;
}

function sliceTailByUtf8Bytes(
  text: string,
  maxBytes: number,
): { text: string; bytes: number; trimmed: boolean } {
  if (maxBytes <= 0) {
    return { text: "", bytes: 0, trimmed: text.length > 0 };
  }
  let bytes = 0;
  let start = text.length;
  while (start > 0) {
    let cpStart = start - 1;
    let cp = text.charCodeAt(cpStart);
    if (cp >= 0xdc00 && cp <= 0xdfff && cpStart > 0) {
      const hi = text.charCodeAt(cpStart - 1);
      if (hi >= 0xd800 && hi <= 0xdbff) {
        cpStart -= 1;
        cp = ((hi - 0xd800) << 10) + (cp - 0xdc00) + 0x10000;
      }
    }
    const cpBytes = utf8ByteLengthOfCodePoint(cp);
    if (bytes + cpBytes > maxBytes) {
      break;
    }
    bytes += cpBytes;
    start = cpStart;
  }
  if (start === 0) {
    return { text, bytes, trimmed: false };
  }
  return { text: text.slice(start), bytes, trimmed: true };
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

function formatTemplate(template: string, vars: Record<string, string>): string {
  let out = template;
  for (const [k, v] of Object.entries(vars)) {
    out = out.replace(`{${k}}`, v);
  }
  return out;
}

function defaultShouldSend(e: KeyboardEvent): boolean {
  if (e.isComposing || e.keyCode === 229) return false;
  return e.key === "Enter" && !e.shiftKey && !e.ctrlKey && !e.metaKey && !e.altKey;
}

function requireElement<T extends HTMLElement>(id: string, provided?: T): T {
  if (provided) return provided;
  const el = document.getElementById(id);
  if (!el) {
    throw new Error(`Missing required element #${id}`);
  }
  return el as T;
}

export function mountShellUi(options: ShellUiOptions): ShellUiController {
  const { transport } = options;
  const ac = new AbortController();
  const { signal } = ac;

  const threadEl = requireElement<HTMLElement>("thread", options.threadEl);
  const composerEl = requireElement<HTMLElement>("composer", options.composerEl);
  const inputEl = requireElement<HTMLTextAreaElement>("input", options.inputEl);
  const sendBtn = requireElement<HTMLButtonElement>("send", options.sendBtn);
  const effortEl = requireElement<HTMLElement>("effort", options.effortEl);
  const shellBadgeLabelEl =
    options.shellBadgeLabelEl !== undefined
      ? options.shellBadgeLabelEl
      : document.getElementById("shellBadgeLabel");
  const shellWhereEl =
    options.shellWhereEl !== undefined
      ? options.shellWhereEl
      : document.getElementById("shellWhere");

  const maxOutputBytes = Math.max(
    1,
    Math.floor(options.maxOutputBytes ?? DEFAULT_MAX_OUTPUT_BYTES),
  );
  let explicitLang: Lang = options.lang ?? "ja";
  let currentSessionId: string | null = options.sessionId ?? null;
  let currentCwd: string = options.cwd ?? "";
  let activeRun: ShellRunView | null = null;
  let isRemounting = false;
  const pendingByReqId = new Map<string, ShellRunView>();
  const runsByRunId = new Map<string, ShellRunView>();

  const shouldSend = options.shouldSend ?? defaultShouldSend;

  function currentLang(): Lang {
    return options.getLang ? options.getLang() : explicitLang;
  }

  function msg(key: Parameters<typeof t>[1]): string {
    return t(currentLang(), key);
  }

  function isShellMode(): boolean {
    return inputEl.value.startsWith("!");
  }

  function syncShellBadge(): void {
    if (shellBadgeLabelEl) {
      shellBadgeLabelEl.textContent = msg("shell.mode");
    }
    if (shellWhereEl) {
      shellWhereEl.textContent = currentCwd
        ? formatTemplate(msg("chat.shellWhere"), { path: currentCwd })
        : "";
    }
  }

  function syncSendButton(): void {
    if (activeRun !== null) {
      const abortLabel = msg("chat.shellAbort");
      sendBtn.disabled = false;
      sendBtn.classList.add("shell-abort");
      sendBtn.dataset.action = "shell-abort";
      sendBtn.title = abortLabel;
      sendBtn.setAttribute("aria-label", abortLabel);
      sendBtn.replaceChildren(document.createTextNode(abortLabel));
      return;
    }

    const sendLabel = msg("chat.send");
    sendBtn.classList.remove("shell-abort");
    sendBtn.dataset.action = "send";
    sendBtn.title = sendLabel;
    sendBtn.setAttribute("aria-label", sendLabel);
    sendBtn.replaceChildren(createSendArrowIcon());

    const shellMode = isShellMode();
    const trimmed = shellMode ? inputEl.value.slice(1).trim() : inputEl.value.trim();
    sendBtn.disabled = trimmed.length === 0;
  }

  function syncComposer(): void {
    const shellMode = isShellMode();
    composerEl.classList.toggle("shell-mode", shellMode);
    composerEl.dataset.mode = shellMode ? "shell" : "chat";
    effortEl.hidden = shellMode;
    syncShellBadge();
    syncSendButton();
  }

  function isThreadLoading(): boolean {
    return threadEl.firstElementChild?.classList.contains("loader") === true;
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

  function renderRunningStatus(statusEl: HTMLElement): void {
    statusEl.className = "shell-status running";
    statusEl.dataset.state = "running";
    delete statusEl.dataset.exitCode;
    const spin = document.createElement("span");
    spin.className = "shell-spin";
    spin.setAttribute("aria-hidden", "true");
    statusEl.replaceChildren(spin, document.createTextNode(msg("shell.running")));
  }

  function refreshCardI18n(cardEl: HTMLElement): void {
    const cwdEl = cardEl.querySelector<HTMLElement>(".shell-head .cwd");
    if (cwdEl) {
      cwdEl.setAttribute("aria-label", msg("shell.cwd"));
    }
    const statusEl = cardEl.querySelector<HTMLElement>(".shell-head .shell-status");
    if (statusEl) {
      const state = statusEl.dataset.state;
      if (state === "running") {
        renderRunningStatus(statusEl);
      } else if (state === "aborted") {
        statusEl.textContent = msg("shell.aborted");
      } else if (state === "exited") {
        statusEl.textContent = formatTemplate(msg("shell.exit"), {
          code: statusEl.dataset.exitCode ?? "",
        });
      }
    }
    const truncatedEl = cardEl.querySelector<HTMLElement>(".shell-truncated");
    if (truncatedEl) {
      truncatedEl.textContent = msg("shell.truncated");
    }
  }

  function refreshAllMountedCardsI18n(): void {
    const cards = threadEl.querySelectorAll<HTMLElement>('[data-shell-ui="1"]');
    for (const card of Array.from(cards)) {
      refreshCardI18n(card);
    }
  }

  function collectDetachedCardsFromRecords(
    records: MutationRecord[],
    out: Set<HTMLElement>,
  ): void {
    if (!currentSessionId) return;
    for (const record of records) {
      for (const node of Array.from(record.removedNodes)) {
        if (node.nodeType !== Node.ELEMENT_NODE) continue;
        const el = node as HTMLElement;
        if (
          el.dataset.shellUi === "1" &&
          el.dataset.sessionId === currentSessionId &&
          !threadEl.contains(el)
        ) {
          out.add(el);
        }
        const nested = el.querySelectorAll<HTMLElement>('[data-shell-ui="1"]');
        for (const card of Array.from(nested)) {
          if (card.dataset.sessionId === currentSessionId && !threadEl.contains(card)) {
            out.add(card);
          }
        }
      }
    }
  }

  function restoreDetachedCards(records: MutationRecord[]): void {
    if (isRemounting || isThreadLoading()) {
      return;
    }

    const cardsToRestore = new Set<HTMLElement>();
    collectDetachedCardsFromRecords(records, cardsToRestore);

    if (currentSessionId) {
      for (const run of pendingByReqId.values()) {
        if (run.sessionId === currentSessionId && !threadEl.contains(run.cardEl)) {
          cardsToRestore.add(run.cardEl);
        }
      }
      for (const run of runsByRunId.values()) {
        if (run.sessionId === currentSessionId && !threadEl.contains(run.cardEl)) {
          cardsToRestore.add(run.cardEl);
        }
      }
    }

    if (cardsToRestore.size === 0) {
      if (records.length > 0) {
        syncComposer();
      }
      return;
    }

    isRemounting = true;
    try {
      const inner = ensureThreadInner();
      for (const cardEl of cardsToRestore) {
        refreshCardI18n(cardEl);
        inner.appendChild(cardEl);
      }
      syncComposer();
      threadObserver.takeRecords();
    } finally {
      isRemounting = false;
    }
  }

  function ensureRunMounted(run: ShellRunView): void {
    const pendingRecords = threadObserver.takeRecords();
    if (pendingRecords.length > 0) {
      restoreDetachedCards(pendingRecords);
    }
    if (
      currentSessionId &&
      run.sessionId === currentSessionId &&
      !threadEl.contains(run.cardEl) &&
      !isThreadLoading()
    ) {
      isRemounting = true;
      try {
        const inner = ensureThreadInner();
        refreshCardI18n(run.cardEl);
        inner.appendChild(run.cardEl);
        syncComposer();
        threadObserver.takeRecords();
      } finally {
        isRemounting = false;
      }
    }
  }

  const threadObserver = new MutationObserver((records) => {
    restoreDetachedCards(records);
  });
  threadObserver.observe(threadEl, { childList: true });

  const docObserver = new MutationObserver(() => {
    refreshAllMountedCardsI18n();
    syncComposer();
  });
  docObserver.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["lang"],
  });

  function createRunCard(
    reqId: string | null,
    runId: string | null,
    sessionId: string,
    command: string,
    cwd: string,
  ): ShellRunView {
    isRemounting = true;
    let cardEl: HTMLElement;
    let statusEl: HTMLElement;
    try {
      const inner = ensureThreadInner();

      cardEl = document.createElement("div");
      cardEl.className = "msg-shell";
      cardEl.dataset.shellUi = "1";
      cardEl.dataset.sessionId = sessionId;
      if (runId) {
        cardEl.dataset.runId = runId;
      }

      const headEl = document.createElement("div");
      headEl.className = "shell-head";

      const promptEl = document.createElement("span");
      promptEl.className = "prompt";
      promptEl.textContent = "$";
      headEl.appendChild(promptEl);

      const cmdEl = document.createElement("span");
      cmdEl.className = "cmd";
      cmdEl.textContent = command;
      headEl.appendChild(cmdEl);

      if (cwd) {
        const cwdEl = document.createElement("span");
        cwdEl.className = "cwd";
        cwdEl.title = cwd;
        cwdEl.setAttribute("aria-label", msg("shell.cwd"));
        cwdEl.textContent = cwd;
        headEl.appendChild(cwdEl);
      }

      statusEl = document.createElement("span");
      renderRunningStatus(statusEl);
      headEl.appendChild(statusEl);

      cardEl.appendChild(headEl);
      inner.appendChild(cardEl);
      threadObserver.takeRecords();
    } finally {
      isRemounting = false;
    }

    return {
      reqId,
      runId,
      sessionId,
      command,
      cwd,
      abortPending: false,
      cardEl,
      statusEl,
      outEl: null,
      truncatedEl: null,
      chunks: [],
      chunkHead: 0,
      outputBytes: 0,
      truncated: false,
    };
  }

  function showTruncatedNotice(run: ShellRunView): void {
    if (!run.truncatedEl) {
      const notice = document.createElement("div");
      notice.className = "shell-truncated";
      notice.setAttribute("role", "note");
      notice.textContent = msg("shell.truncated");
      if (run.outEl) {
        run.cardEl.insertBefore(notice, run.outEl);
      } else {
        run.cardEl.appendChild(notice);
      }
      run.truncatedEl = notice;
    } else {
      run.truncatedEl.textContent = msg("shell.truncated");
    }
  }

  function appendChunkText(run: ShellRunView, data: string): void {
    if (!data) return;
    if (!run.outEl) {
      const pre = document.createElement("pre");
      pre.className = "shell-out";
      run.cardEl.appendChild(pre);
      run.outEl = pre;
    }

    const chunkBytes = utf8ByteLength(data);
    if (chunkBytes > maxOutputBytes) {
      run.outEl.replaceChildren();
      run.chunks = [];
      run.chunkHead = 0;
      run.outputBytes = 0;

      const tail = sliceTailByUtf8Bytes(data, maxOutputBytes);
      if (tail.text) {
        // HTML として解釈させず、必ずテキストノードとして追記する
        const node = document.createTextNode(tail.text);
        run.outEl.appendChild(node);
        run.chunks.push({ node, bytes: tail.bytes });
        run.outputBytes = tail.bytes;
      }
      run.truncated = true;
      showTruncatedNotice(run);
      return;
    }

    // HTML として解釈させず、必ずテキストノードとして追記する
    const node = document.createTextNode(data);
    run.outEl.appendChild(node);
    run.chunks.push({ node, bytes: chunkBytes });
    run.outputBytes += chunkBytes;

    while (run.outputBytes > maxOutputBytes && run.chunkHead < run.chunks.length) {
      run.truncated = true;
      const excess = run.outputBytes - maxOutputBytes;
      const head = run.chunks[run.chunkHead];
      if (head.bytes <= excess) {
        head.node.remove();
        run.outputBytes -= head.bytes;
        run.chunkHead += 1;
      } else {
        const keepBytes = head.bytes - excess;
        const trimmed = sliceTailByUtf8Bytes(head.node.data, keepBytes);
        if (!trimmed.text) {
          head.node.remove();
          run.outputBytes -= head.bytes;
          run.chunkHead += 1;
        } else {
          head.node.data = trimmed.text;
          run.outputBytes -= head.bytes - trimmed.bytes;
          head.bytes = trimmed.bytes;
          break;
        }
      }
    }

    if (run.chunkHead > 64 && run.chunkHead * 2 >= run.chunks.length) {
      run.chunks = run.chunks.slice(run.chunkHead);
      run.chunkHead = 0;
    }

    if (run.truncated) {
      showTruncatedNotice(run);
    }
  }

  function submitCommand(command: string): boolean {
    const trimmed = command.trim();
    if (!trimmed || !currentSessionId || activeRun !== null) {
      return false;
    }
    const payload: ShellExec = {
      sessionId: currentSessionId,
      command: trimmed,
    };
    const reqId = transport.send("shell.exec", payload);
    if (reqId === null) {
      return false;
    }
    const run = createRunCard(reqId, null, currentSessionId, trimmed, currentCwd);
    pendingByReqId.set(reqId, run);
    activeRun = run;
    syncComposer();
    return true;
  }

  function abortActive(): boolean {
    if (!activeRun) return false;
    if (activeRun.runId) {
      const payload: ShellAbort = { runId: activeRun.runId };
      return transport.send("shell.abort", payload) !== null;
    }
    activeRun.abortPending = true;
    return true;
  }

  function submitFromInput(): boolean {
    if (!isShellMode()) return false;
    const command = inputEl.value.slice(1).trim();
    if (!command) return false;
    const ok = submitCommand(command);
    if (ok) {
      inputEl.value = "";
      syncComposer();
    }
    return ok;
  }

  function handleEnvelope(env: Envelope): void {
    if (env.type === "shell.exec" && env.ref) {
      const run = pendingByReqId.get(env.ref);
      if (!run) return;
      pendingByReqId.delete(env.ref);
      ensureRunMounted(run);

      if (env.error) {
        run.statusEl.className = "shell-status err";
        run.statusEl.dataset.state = "error";
        setErrorText(run.statusEl, msg(errorMessageKey(env.error.code)), env.error.message);
        run.chunks = [];
        run.chunkHead = 0;
        if (activeRun === run) {
          activeRun = null;
          syncComposer();
        }
        return;
      }

      const data = env.data as ShellExecResponse | null;
      if (data && typeof data.runId === "string") {
        run.runId = data.runId;
        run.cardEl.dataset.runId = data.runId;
        runsByRunId.set(data.runId, run);
        if (run.abortPending) {
          run.abortPending = false;
          const abortPayload: ShellAbort = { runId: data.runId };
          transport.send("shell.abort", abortPayload);
        }
      } else if (activeRun === run) {
        activeRun = null;
      }
      syncComposer();
      return;
    }

    if (env.type === "shell.chunk" && env.data && typeof env.data === "object") {
      const chunk = env.data as ShellChunk;
      if (typeof chunk.runId !== "string" || typeof chunk.data !== "string") {
        return;
      }
      let run = runsByRunId.get(chunk.runId);
      if (!run && currentSessionId && chunk.sessionId === currentSessionId) {
        run = createRunCard(null, chunk.runId, chunk.sessionId, "", currentCwd);
        runsByRunId.set(chunk.runId, run);
        if (activeRun === null) {
          activeRun = run;
          syncComposer();
        }
      }
      if (run) {
        ensureRunMounted(run);
        appendChunkText(run, chunk.data);
      }
      return;
    }

    if (env.type === "shell.exit" && env.data && typeof env.data === "object") {
      const exit = env.data as ShellExit;
      if (typeof exit.runId !== "string") {
        return;
      }
      const run = runsByRunId.get(exit.runId);
      if (!run) {
        return;
      }
      ensureRunMounted(run);

      if (exit.status === "aborted") {
        run.statusEl.className = "shell-status err";
        run.statusEl.dataset.state = "aborted";
        delete run.statusEl.dataset.exitCode;
        run.statusEl.textContent = msg("shell.aborted");
      } else {
        const ok = exit.exitCode === 0;
        run.statusEl.className = ok ? "shell-status ok" : "shell-status err";
        run.statusEl.dataset.state = "exited";
        if (exit.exitCode !== null) {
          run.statusEl.dataset.exitCode = String(exit.exitCode);
        } else {
          delete run.statusEl.dataset.exitCode;
        }
        run.statusEl.textContent = formatTemplate(msg("shell.exit"), {
          code: String(exit.exitCode ?? ""),
        });
      }

      if (exit.truncated || run.truncated) {
        showTruncatedNotice(run);
      }

      runsByRunId.delete(exit.runId);
      run.chunks = [];
      run.chunkHead = 0;

      if (activeRun === run) {
        activeRun = null;
        syncComposer();
      }
    }
  }

  // DOM イベント結線
  inputEl.addEventListener("input", syncComposer, { signal });

  inputEl.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      if (e.isComposing || e.keyCode === 229) return;
      if (!shouldSend(e)) return;
      if (!isShellMode()) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      if (activeRun === null) {
        submitFromInput();
      }
    },
    { capture: true, signal },
  );

  sendBtn.addEventListener(
    "click",
    (e: MouseEvent) => {
      // チャット実行中の「停止」ボタンはチャット側に任せる（! 入力中でも shell.exec へ流さない）
      if (activeRun === null && sendBtn.dataset.action === "chat-abort") return;
      if (activeRun !== null) {
        e.preventDefault();
        e.stopImmediatePropagation();
        abortActive();
        return;
      }
      if (isShellMode()) {
        e.preventDefault();
        e.stopImmediatePropagation();
        submitFromInput();
      }
    },
    { capture: true, signal },
  );

  const unsubscribe = transport.onMessage(handleEnvelope);

  // 初期反映
  syncComposer();

  return {
    setSession: (sessionId, cwd) => {
      currentSessionId = sessionId;
      if (cwd !== undefined) {
        currentCwd = cwd;
      }
      syncComposer();
    },
    setLang: (lang) => {
      explicitLang = lang;
      refreshAllMountedCardsI18n();
      syncComposer();
    },
    isShellMode,
    getActiveRunId: () => activeRun?.runId ?? null,
    getTrackedRunCount: () => pendingByReqId.size + runsByRunId.size,
    getTrackedRuns: () => {
      const seen = new Set<ShellRunView>();
      const out: TrackedShellRun[] = [];
      for (const run of pendingByReqId.values()) {
        if (seen.has(run)) continue;
        seen.add(run);
        out.push({
          reqId: run.reqId,
          runId: run.runId,
          sessionId: run.sessionId,
          command: run.command,
          cardEl: run.cardEl,
        });
      }
      for (const run of runsByRunId.values()) {
        if (seen.has(run)) continue;
        seen.add(run);
        out.push({
          reqId: run.reqId,
          runId: run.runId,
          sessionId: run.sessionId,
          command: run.command,
          cardEl: run.cardEl,
        });
      }
      return out;
    },
    submitCommand,
    abortActive,
    handleEnvelope,
    destroy: () => {
      ac.abort();
      unsubscribe();
      threadObserver.disconnect();
      docObserver.disconnect();
      pendingByReqId.clear();
      runsByRunId.clear();
      activeRun = null;
    },
  };
}
