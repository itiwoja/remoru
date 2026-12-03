import type { HistoryReloadReason } from "./conn";
import { t, type Key, type Lang } from "./i18n";
import type {
  Envelope,
  HistLoad,
  HistLoadResponse,
  HistMessage,
  HistMore,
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

  let pendingLoadReqId: string | null = null;
  let pendingMoreReqId: string | null = null;
  let externalReloadHandledInTurn = false;
  let hasSeenWelcome = false;
  let disposed = false;

  const msg = (key: Key): string => t(lang, key);

  function buildMessageElement(m: HistMessage): HTMLElement {
    return renderMessageElement(m, { msg, onOpenFile, renderShellMessage });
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

  function render(preserveScroll = false): void {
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

    if (preserveScroll) {
      const delta = container.scrollHeight - prevScrollHeight;
      if (delta > 0) {
        container.scrollTop = prevScrollTop + delta;
      }
    }
  }

  function sendHistLoad(isReload: boolean): void {
    if (!sessionId) return;
    const payload: HistLoad = { sessionId };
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
    if (state.lang !== lang) {
      lang = state.lang;
      render();
    }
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
      unsubMessage();
      unsubReload?.();
      unsubStore?.();
    },
  };
}
