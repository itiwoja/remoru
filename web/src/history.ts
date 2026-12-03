import type { HistoryReloadReason } from "./conn";
import { t, type Key, type Lang } from "./i18n";
import type {
  Envelope,
  HistLoad,
  HistLoadResponse,
  HistMessage,
  HistMore,
  Part,
} from "./protocol.gen";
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

const SVG_NS = "http://www.w3.org/2000/svg";

function createSvgIcon(paths: Array<{ d: string }>): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  for (const item of paths) {
    const p = document.createElementNS(SVG_NS, "path");
    p.setAttribute("d", item.d);
    svg.appendChild(p);
  }
  return svg;
}

const iconTerminal = () => createSvgIcon([{ d: "m4 17 6-6-6-6M12 19h8" }]);
const iconFile = () =>
  createSvgIcon([
    { d: "M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8Z" },
    { d: "M14 3v5h5" },
  ]);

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

/**
 * メッセージ配列を `seq` 昇順（画面の古い→新しい順）に整列し、重複 `seq` を除く。
 */
function sortAscendingUnique(list: ReadonlyArray<HistMessage>): HistMessage[] {
  const bySeq = new Map<number, HistMessage>();
  for (const m of list) {
    bySeq.set(m.seq, m);
  }
  return Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
}

/**
 * `hist.more` で届いた古いメッセージを既存メッセージの先頭に統合する。
 */
function mergeOlderMessages(
  older: ReadonlyArray<HistMessage>,
  existing: ReadonlyArray<HistMessage>,
): HistMessage[] {
  const bySeq = new Map<number, HistMessage>();
  for (const m of older) {
    bySeq.set(m.seq, m);
  }
  for (const m of existing) {
    bySeq.set(m.seq, m);
  }
  return Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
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

  function buildPartElement(part: Part): HTMLElement {
    if (part.kind === "text") {
      const p = document.createElement("p");
      p.className = "hist-part-text";
      p.dataset.partKind = "text";
      p.textContent = part.text;
      return p;
    }

    if (part.kind === "tool") {
      const step = document.createElement("div");
      step.className = "step";
      step.dataset.partKind = "tool";
      step.dataset.toolId = part.toolId;
      step.dataset.toolState = part.state;

      const head = document.createElement("div");
      head.className = "step-head";
      head.appendChild(iconTerminal());
      const grow = document.createElement("span");
      grow.className = "grow";
      grow.textContent = msg("chat.ran");
      head.appendChild(grow);
      if (part.name) {
        const nameEl = document.createElement("span");
        nameEl.className = "hist-tool-name";
        nameEl.textContent = part.name;
        head.appendChild(nameEl);
      }
      step.appendChild(head);

      const body = document.createElement("pre");
      body.className = "step-body";
      body.textContent = part.summary || part.name;
      step.appendChild(body);
      return step;
    }

    const step = document.createElement("div");
    step.className = "step";
    step.dataset.partKind = "file_edit";

    const head = document.createElement("div");
    head.className = "step-head";
    head.appendChild(iconFile());
    const grow = document.createElement("span");
    grow.className = "grow";
    grow.textContent = msg("chat.edited");
    head.appendChild(grow);

    const addSpan = document.createElement("span");
    addSpan.className = "add";
    addSpan.textContent = `+${part.added}`;
    const delSpan = document.createElement("span");
    delSpan.className = "del";
    delSpan.textContent = `−${part.removed}`;
    head.appendChild(addSpan);
    head.appendChild(delSpan);
    step.appendChild(head);

    const fileBtn = document.createElement("button");
    fileBtn.type = "button";
    fileBtn.className = "diff-file";
    fileBtn.dataset.file = part.path;
    const fileName = document.createElement("span");
    fileName.className = "grow";
    fileName.textContent = part.path;
    const fileAdd = document.createElement("span");
    fileAdd.className = "add";
    fileAdd.textContent = `+${part.added}`;
    const fileDel = document.createElement("span");
    fileDel.className = "del";
    fileDel.textContent = `−${part.removed}`;
    fileBtn.appendChild(fileName);
    fileBtn.appendChild(fileAdd);
    fileBtn.appendChild(fileDel);
    if (onOpenFile) {
      fileBtn.addEventListener("click", () => {
        onOpenFile(part.path);
      });
    }
    step.appendChild(fileBtn);
    return step;
  }

  function buildMessageElement(m: HistMessage): HTMLElement {
    if (m.kind === "shell") {
      if (renderShellMessage) {
        const custom = renderShellMessage(m);
        if (!custom.dataset.seq) {
          custom.dataset.seq = String(m.seq);
        }
        return custom;
      }
      // #10 が cwd・exit code の色付きカードを担当するため、ここでは最小の中立表示のみ行う
      const card = document.createElement("div");
      card.className = "msg-shell hist-shell-fallback";
      card.dataset.seq = String(m.seq);
      card.dataset.kind = "shell";
      const head = document.createElement("div");
      head.className = "shell-head";
      const prompt = document.createElement("span");
      prompt.className = "prompt";
      prompt.textContent = "$";
      const cmd = document.createElement("span");
      cmd.className = "cmd";
      cmd.textContent = m.content;
      head.appendChild(prompt);
      head.appendChild(cmd);
      card.appendChild(head);
      return card;
    }

    if (m.role === "user") {
      const wrap = document.createElement("div");
      wrap.className = "msg-user-wrap";
      wrap.dataset.seq = String(m.seq);
      const bubble = document.createElement("div");
      bubble.className = "msg-user";
      bubble.textContent = m.content;
      wrap.appendChild(bubble);
      return wrap;
    }

    const ai = document.createElement("div");
    ai.className = "msg-ai";
    ai.dataset.seq = String(m.seq);
    if (m.parts && m.parts.length > 0) {
      for (const part of m.parts) {
        ai.appendChild(buildPartElement(part));
      }
    } else if (m.content) {
      const p = document.createElement("p");
      p.textContent = m.content;
      ai.appendChild(p);
    }
    return ai;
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
