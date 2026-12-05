import type { HistoryReloadReason } from "./conn";
import { t, type Key, type Lang } from "./i18n";
import type {
  Envelope,
  HistLoad,
  HistLoadResponse,
  HistMessage,
  HistMore,
  ShellOutput,
} from "./protocol.gen";
import {
  buildMessageElement as renderMessageElement,
  mergeOlderMessages,
  sortAscendingUnique,
} from "./render-message";
import type { ConnStore } from "./state";

export const DEFAULT_HIST_MORE_LIMIT = 500;

export interface HistoryTransport {
  send(type: string, data: unknown): string | null;
  onMessage(listener: (env: Envelope) => void): () => void;
  setActiveSession?: (sessionId: string | null) => void;
  onHistoryReload?: (
    listener: (
      sessionId: string | null,
      reason: HistoryReloadReason,
      requestId: string | null,
    ) => void,
  ) => () => void;
  markHistoryReloaded?: () => void;
}

export interface HistoryRenderContext {
  sessionId: string | null;
  loading: boolean;
  reloading: boolean;
}

export type HistoryPrepareRender = (
  messages: ReadonlyArray<HistMessage>,
  context: HistoryRenderContext,
) => ReadonlyArray<HistMessage>;

export interface HistoryViewOptions {
  container: HTMLElement;
  transport: HistoryTransport;
  store?: ConnStore;
  lang?: Lang;
  pageLimit?: number;
  hostLabel?: string;
  pathLabel?: string;
  onOpenFile?: (path: string) => void;
  renderShellMessage?: (message: HistMessage) => HTMLElement;
  prepareRender?: HistoryPrepareRender;
}

export interface HistoryViewController {
  load(sessionId: string): void;
  reload(): void;
  loadMore(): void;
  clear(): void;
  setLang(lang: Lang): void;
  setContext(ctx: { hostLabel?: string; pathLabel?: string }): void;
  setPrepareRender?: (prepare: HistoryPrepareRender | null) => void;
  getMessages(): ReadonlyArray<HistMessage>;
  hasMore(): boolean;
  getOldestSeq(): number | null;
  dispose(): void;
}

function formatTemplate(template: string, vars: Record<string, string>): string {
  let out = template;
  for (const [k, v] of Object.entries(vars)) {
    out = out.replace(`{${k}}`, v);
  }
  return out;
}

function isHistLoadResponse(data: unknown): data is HistLoadResponse {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  return (
    Array.isArray(rec.messages) &&
    (rec.oldestSeq === null || typeof rec.oldestSeq === "number") &&
    typeof rec.hasMore === "boolean"
  );
}

export function mountHistoryView(options: HistoryViewOptions): HistoryViewController {
  const { container, transport, store, onOpenFile, renderShellMessage } = options;
  const pageLimit = Math.max(1, Math.floor(options.pageLimit ?? DEFAULT_HIST_MORE_LIMIT));

  let prepareRender: HistoryPrepareRender | null = options.prepareRender ?? null;
  let lang: Lang = options.lang ?? store?.getState().lang ?? "ja";
  let hostLabel = options.hostLabel ?? "";
  let pathLabel = options.pathLabel ?? "";

  let sessionId: string | null = null;
  let messages: HistMessage[] = [];
  let oldestSeq: number | null = null;
  let hasMore = false;
  let loading = false;
  let reloading = false;
  let loadingMore = false;
  let loadedMoreOnce = false;
  let loadedForSession = false;

  // 保存出力は一度に1件だけ開き、セッション切替・再取得時に破棄する。
  const shellOutputs = new Map<number, { text: string; nextOffset: number | null; loading: boolean; error: boolean; started: boolean }>();
  const pendingShell = new Map<string, { seq: number; offset: number }>();

  let pendingLoadReqId: string | null = null;
  let pendingMoreReqId: string | null = null;
  let externalReloadHandledInTurn = false;
  let hasSeenWelcome = false;
  let disposed = false;

  const msg = (key: Key): string => t(lang, key);

  function buildMessageElement(m: HistMessage): HTMLElement {
    const card = renderMessageElement(m, { msg, onOpenFile, renderShellMessage });
    if (m.kind !== "shell" || m.status === "running" || m.outputBytes === 0) return card;
    const output = shellOutputs.get(m.seq);
    if (m.outputTruncated) {
      const notice = document.createElement("div");
      notice.className = "shell-truncated";
      notice.textContent = msg("shell.truncated");
      card.appendChild(notice);
    }
    if (output?.started) {
      const pre = document.createElement("pre");
      pre.className = "shell-out";
      pre.textContent = output.text;
      card.appendChild(pre);
    }
    if (output?.error) {
      const error = document.createElement("div");
      error.setAttribute("role", "alert");
      error.textContent = msg("shell.outputError");
      card.appendChild(error);
    }
    if (!output?.started || output.nextOffset !== null || output.error) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "btn btn-ghost";
      button.dataset.role = "shell-output";
      button.disabled = output?.loading ?? false;
      button.textContent = output?.loading ? msg("hist.loading") : output?.started ? msg("shell.outputMore") : msg("shell.outputLoad");
      button.addEventListener("click", () => loadShellOutput(m.seq));
      card.appendChild(button);
    }
    return card;
  }

  function loadShellOutput(seq: number): void {
    if (!sessionId) return;
    if (!shellOutputs.has(seq)) {
      shellOutputs.clear();
      pendingShell.clear();
    }
    const output = shellOutputs.get(seq) ?? { text: "", nextOffset: 0, loading: false, error: false, started: false };
    if (output.loading) return;
    const offset = output.nextOffset ?? 0;
    const payload: ShellOutput = { sessionId, seq, offset };
    const reqId = transport.send("shell.output", payload);
    output.loading = reqId !== null;
    output.error = reqId === null;
    shellOutputs.set(seq, output);
    if (reqId !== null) pendingShell.set(reqId, { seq, offset });
    render("keep");
  }

  function handleShellOutputEnvelope(env: Envelope): void {
    if (!env.ref) return;
    const pending = pendingShell.get(env.ref);
    if (!pending) return;
    pendingShell.delete(env.ref);
    const output = shellOutputs.get(pending.seq);
    if (!output) return;
    output.loading = false;
    const data = env.data as { data?: unknown; nextOffset?: unknown } | null;
    if (env.error || !data || typeof data.data !== "string" ||
        !(data.nextOffset === null || (typeof data.nextOffset === "number" && Number.isSafeInteger(data.nextOffset) && data.nextOffset > pending.offset))) {
      output.error = true;
    } else {
      output.text += data.data;
      output.nextOffset = data.nextOffset;
      output.started = true;
      output.error = false;
    }
    render("keep");
  }

  function renderEmpty(): void {
    container.style.display = "flex";
    const box = document.createElement("div");
    box.className = "empty";
    const h1 = document.createElement("h1");
    h1.textContent = msg("chat.empty");
    box.appendChild(h1);
    if (pathLabel) {
      const p = document.createElement("p");
      p.textContent = formatTemplate(msg("chat.emptySub"), {
        host: hostLabel || msg("app.name"),
        path: pathLabel,
      });
      box.appendChild(p);
    }
    container.replaceChildren(box);
  }

  function renderLoading(): void {
    container.style.display = "flex";
    const loader = document.createElement("div");
    loader.className = "loader";
    loader.setAttribute("role", "status");
    loader.dataset.role = "hist-loading";
    const label = document.createElement("span");
    label.className = "loader-text";
    label.textContent = msg("hist.loading");
    loader.appendChild(label);
    container.replaceChildren(loader);
  }

  function render(preserveScroll: boolean | "keep" = false): void {
    if (disposed) return;

    if (loading && messages.length === 0) {
      renderLoading();
      return;
    }

    const visibleMessages = prepareRender
      ? prepareRender(messages, { sessionId, loading, reloading })
      : messages;

    if (messages.length === 0 && !reloading) {
      renderEmpty();
      return;
    }

    const prevScrollHeight = preserveScroll ? container.scrollHeight : 0;
    const prevScrollTop = preserveScroll ? container.scrollTop : 0;

    container.style.display = "block";
    const inner = document.createElement("div");
    inner.className = "thread-inner";

    if (reloading) {
      const status = document.createElement("div");
      status.className = "hist-status";
      status.setAttribute("role", "status");
      status.dataset.role = "hist-reloading";
      status.textContent = msg("hist.reloading");
      inner.appendChild(status);
    }

    if (hasMore && oldestSeq !== null) {
      const wrap = document.createElement("div");
      wrap.className = "hist-load-more-wrap";
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "btn btn-ghost hist-load-more";
      btn.dataset.role = "hist-load-more";
      btn.disabled = loadingMore;
      btn.textContent = loadingMore ? msg("hist.loading") : msg("hist.loadMore");
      btn.addEventListener("click", () => {
        loadMore();
      });
      wrap.appendChild(btn);
      inner.appendChild(wrap);
    } else if (loadedMoreOnce && !hasMore && messages.length > 0) {
      const noMore = document.createElement("div");
      noMore.className = "hist-no-more";
      noMore.dataset.role = "hist-no-more";
      noMore.textContent = msg("hist.noMore");
      inner.appendChild(noMore);
    }

    for (const m of visibleMessages) {
      inner.appendChild(buildMessageElement(m));
    }

    container.replaceChildren(inner);

    if (preserveScroll === "keep") {
      container.scrollTop = prevScrollTop;
    } else if (preserveScroll) {
      const delta = container.scrollHeight - prevScrollHeight;
      if (delta > 0) {
        container.scrollTop = prevScrollTop + delta;
      }
    }
  }

  function sendHistLoad(isReload: boolean): void {
    if (!sessionId) return;
    const payload: HistLoad = { sessionId };
    shellOutputs.clear();
    pendingShell.clear();
    pendingMoreReqId = null;
    loadingMore = false;
    externalReloadHandledInTurn = false;

    const reqId = transport.send("hist.load", payload);
    pendingLoadReqId = reqId;
    if (isReload) {
      reloading = reqId !== null;
      loading = false;
    } else {
      loading = reqId !== null;
      reloading = false;
    }
    render();
  }

  function load(nextSessionId: string): void {
    sessionId = nextSessionId;
    messages = [];
    oldestSeq = null;
    hasMore = false;
    loadedMoreOnce = false;
    loadedForSession = false;
    pendingLoadReqId = null;
    pendingMoreReqId = null;
    externalReloadHandledInTurn = false;
    loadingMore = false;
    reloading = false;

    transport.setActiveSession?.(nextSessionId);
    sendHistLoad(false);
  }

  function reload(): void {
    if (!sessionId) return;
    sendHistLoad(true);
  }

  function loadMore(): void {
    if (!sessionId || !hasMore || oldestSeq === null || loadingMore || reloading) return;
    const payload: HistMore = {
      sessionId,
      beforeSeq: oldestSeq,
      limit: pageLimit,
    };
    const reqId = transport.send("hist.more", payload);
    if (reqId === null) return;
    pendingMoreReqId = reqId;
    loadingMore = true;
    render();
  }

  function clear(): void {
    sessionId = null;
    shellOutputs.clear();
    pendingShell.clear();
    messages = [];
    oldestSeq = null;
    hasMore = false;
    loading = false;
    reloading = false;
    loadingMore = false;
    loadedMoreOnce = false;
    loadedForSession = false;
    pendingLoadReqId = null;
    pendingMoreReqId = null;
    externalReloadHandledInTurn = false;
    transport.setActiveSession?.(null);
    render();
  }

  function handleHistLoadEnvelope(env: Envelope): void {
    if (pendingLoadReqId === null || env.ref !== pendingLoadReqId) {
      return;
    }

    pendingLoadReqId = null;
    externalReloadHandledInTurn = false;
    loading = false;
    reloading = false;
    loadingMore = false;
    pendingMoreReqId = null;
    transport.markHistoryReloaded?.();

    if (!env.error && isHistLoadResponse(env.data)) {
      messages = sortAscendingUnique(env.data.messages);
      oldestSeq = env.data.oldestSeq;
      hasMore = env.data.hasMore;
      loadedMoreOnce = false;
      loadedForSession = true;
    }
    render();
  }

  function handleHistMoreEnvelope(env: Envelope): void {
    if (pendingMoreReqId === null || env.ref !== pendingMoreReqId) {
      return;
    }

    pendingMoreReqId = null;
    loadingMore = false;

    if (env.error?.code === "SEQ_TOO_OLD") {
      reload();
      return;
    }

    if (!env.error && isHistLoadResponse(env.data)) {
      messages = mergeOlderMessages(env.data.messages, messages);
      hasMore = env.data.hasMore;
      if (env.data.oldestSeq !== null) {
        oldestSeq = env.data.oldestSeq;
      } else if (messages.length > 0) {
        oldestSeq = messages[0].seq;
      } else {
        oldestSeq = null;
      }
      loadedMoreOnce = true;
      render(true);
      return;
    }

    render();
  }

  const unsubReload = transport.onHistoryReload?.((reloadSessionId, _reason, requestId) => {
    if (disposed) return;
    if (reloadSessionId && reloadSessionId === sessionId && requestId) {
      // 再取得で seq の内容が変わり得る。処理中の旧出力も破棄する。
      shellOutputs.clear();
      pendingShell.clear();
      // ConnClient 側がすでに hist.load を送信済みのため二重送信を避け、同じ reqId の応答だけを待つ
      pendingLoadReqId = requestId;
      pendingMoreReqId = null;
      loadingMore = false;
      loading = false;
      reloading = true;
      externalReloadHandledInTurn = true;
      render();
    }
  });

  const unsubMessage = transport.onMessage((env) => {
    if (disposed) return;

    if (env.type === "shell.output") {
      handleShellOutputEnvelope(env);
      return;
    }

    if (env.type === "hist.load") {
      handleHistLoadEnvelope(env);
      return;
    }

    if (env.type === "hist.more") {
      handleHistMoreEnvelope(env);
      return;
    }

    if (env.type === "conn.welcome") {
      const wasReconnect = hasSeenWelcome;
      hasSeenWelcome = true;
      if (externalReloadHandledInTurn) {
        externalReloadHandledInTurn = false;
        return;
      }
      if (sessionId && (wasReconnect || (!loadedForSession && pendingLoadReqId === null))) {
        reload();
      }
      return;
    }

    if (env.error?.code === "SEQ_TOO_OLD") {
      if (externalReloadHandledInTurn) {
        externalReloadHandledInTurn = false;
        return;
      }
      if (sessionId && pendingLoadReqId === null) {
        reload();
      }
    }
  });

  const unsubStore = store?.subscribe((state) => {
    if (disposed) return;
    let dirty = state.lang !== lang;
    lang = state.lang;
    if (state.phase !== "connected" && pendingShell.size > 0) {
      for (const { seq } of pendingShell.values()) {
        const output = shellOutputs.get(seq);
        if (output) {
          output.loading = false;
          output.error = true;
        }
      }
      pendingShell.clear();
      dirty = true;
    }
    if (dirty) render("keep");
  });

  render();

  return {
    load,
    reload,
    loadMore,
    clear,
    setLang(nextLang: Lang) {
      if (lang === nextLang) return;
      lang = nextLang;
      render();
    },
    setContext(ctx: { hostLabel?: string; pathLabel?: string }) {
      if (ctx.hostLabel !== undefined) hostLabel = ctx.hostLabel;
      if (ctx.pathLabel !== undefined) pathLabel = ctx.pathLabel;
      render();
    },
    setPrepareRender(next: HistoryPrepareRender | null) {
      prepareRender = next;
    },
    getMessages() {
      return messages;
    },
    hasMore() {
      return hasMore;
    },
    getOldestSeq() {
      return oldestSeq;
    },
    dispose() {
      disposed = true;
      pendingShell.clear();
      shellOutputs.clear();
      unsubMessage();
      unsubReload?.();
      unsubStore?.();
    },
  };
}
