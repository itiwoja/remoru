import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { t, type Lang } from "../src/core";
import type {
  ActiveRun,
  AiCommand,
  AiModel,
  AiModelsResponse,
  ChatChunk,
  ChatDone,
  ChatSendResponse,
  ConnWelcome,
  Envelope,
  ErrorBody,
  HarnessKind,
  HistMessage,
  Part,
  ToolState,
} from "../src/protocol.gen";
import { buildMessageElement } from "../src/core";
import {
  mountChatUi,
  type ChatUiController,
  type ChatUiOptions,
  type ChatUiTransport,
} from "../src/chat";

type RequestMock = ReturnType<typeof vi.fn<(type: string, data: unknown) => Promise<unknown>>>;

interface FakeTransport extends ChatUiTransport {
  request: RequestMock & ChatUiTransport["request"];
  emit: (env: Envelope) => void;
  listenerCount: () => number;
}

function createFakeTransport(): FakeTransport {
  const listeners = new Set<(env: Envelope) => void>();
  const request = vi.fn<(type: string, data: unknown) => Promise<unknown>>() as RequestMock &
    ChatUiTransport["request"];
  return {
    request,
    onMessage(listener: (env: Envelope) => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    emit(env: Envelope) {
      for (const listener of Array.from(listeners)) {
        listener(env);
      }
    },
    listenerCount() {
      return listeners.size;
    },
  };
}

function makeEnvelope(
  type: string,
  data: unknown,
  overrides: Partial<Envelope> = {},
): Envelope {
  return {
    v: 1,
    id: overrides.id ?? "h-1",
    type,
    ref: overrides.ref ?? null,
    seq: overrides.seq ?? null,
    data,
    error: overrides.error ?? null,
  };
}

function makeMessage(seq: number, overrides: Partial<HistMessage> = {}): HistMessage {
  return {
    seq,
    role: "assistant",
    kind: "chat",
    content: `msg-${seq}`,
    harness: "pi",
    model: "anthropic/claude-sonnet-4",
    effort: "medium",
    status: "complete",
    exitCode: null,
    outputBytes: null,
    outputTruncated: null,
    createdAt: "2026-12-03T00:00:00Z",
    parts: null,
    ...overrides,
  };
}

function mountChatDom(): {
  threadEl: HTMLElement;
  composerEl: HTMLElement;
  inputEl: HTMLTextAreaElement;
  sendBtn: HTMLButtonElement;
  effortEl: HTMLElement;
  effortBtn: HTMLButtonElement;
  effortMenu: HTMLElement;
  modelTextEl: HTMLElement;
  effortTextEl: HTMLElement;
  compactBtn: HTMLButtonElement;
  compactLabelEl: HTMLElement;
} {
  document.body.innerHTML = `
    <main class="main" id="main">
      <section class="thread" id="thread"></section>
      <div class="composer-wrap">
        <div class="composer" id="composer">
          <textarea id="input" rows="1"></textarea>
          <div class="composer-bar">
            <span class="shell-badge"><span id="shellBadgeLabel"></span> <small id="shellWhere"></small></span>
            <button class="tool-btn" id="attachBtn" type="button"></button>
            <button class="tool-btn" id="compactBtn" type="button" disabled><span id="compactLabel"></span></button>
            <span class="spacer"></span>
            <div class="effort" id="effort">
              <button class="effort-btn" id="effortBtn" type="button" aria-haspopup="menu" aria-expanded="false">
                <span id="modelText"></span><span class="sep">·</span><span id="effortText"></span>
              </button>
              <div class="effort-menu" id="effortMenu" role="menu" hidden></div>
            </div>
            <button class="send" id="send" type="button" disabled></button>
          </div>
        </div>
      </div>
    </main>
  `;
  return {
    threadEl: document.getElementById("thread")!,
    composerEl: document.getElementById("composer")!,
    inputEl: document.getElementById("input") as HTMLTextAreaElement,
    sendBtn: document.getElementById("send") as HTMLButtonElement,
    effortEl: document.getElementById("effort")!,
    effortBtn: document.getElementById("effortBtn") as HTMLButtonElement,
    effortMenu: document.getElementById("effortMenu")!,
    modelTextEl: document.getElementById("modelText")!,
    effortTextEl: document.getElementById("effortText")!,
    compactBtn: document.getElementById("compactBtn") as HTMLButtonElement,
    compactLabelEl: document.getElementById("compactLabel")!,
  };
}

async function flushMicrotasks(count = 6): Promise<void> {
  for (let i = 0; i < count; i += 1) {
    await Promise.resolve();
  }
}

const DEFAULT_MODELS: Record<HarnessKind, AiModel[]> = {
  pi: [
    { id: "anthropic/claude-sonnet-4", name: "Claude Sonnet 4", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
    { id: "openai/gpt-4.1-mini", name: "openai/gpt-4.1-mini", efforts: [], defaultEffort: null },
  ],
  "claude-code": [
    { id: "opus", name: "Claude Opus 5.5", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "high" },
    { id: "haiku", name: "haiku", efforts: [], defaultEffort: null },
  ],
  antigravity: [
    { id: "gemini-4-neon", name: "gemini-4-neon", efforts: ["low", "medium", "high", "xhigh"], defaultEffort: "high" },
    { id: "gemini-pro-orchestrator-neon", name: "gemini-pro-orchestrator-neon", efforts: [], defaultEffort: null },
  ],
};

interface HarnessSetupOptions {
  lang?: Lang;
  sessionId?: string | null;
  repoHarness?: HarnessKind | null;
  plainHttp?: boolean;
  connected?: boolean;
  capabilities?: HarnessKind[];
  activeRuns?: ActiveRun[];
  historyMessages?: HistMessage[];
  modelsByHarness?: Partial<Record<HarnessKind, AiModel[]>>;
  inactive?: boolean;
  useNativeNotification?: boolean;
  now?: () => number;
  onSlashCommand?: (text: string) => string | null;
  getSlashSuggestions?: (text: string) => { insertText: string; label: string; detail?: string }[];
  harnessCommands?: AiCommand[];
  onHarnessSlashCommands?: (commands: ReadonlyArray<AiCommand>) => void;
}

function setupChat(opts: HarnessSetupOptions = {}) {
  const dom = mountChatDom();
  const transport = createFakeTransport();

  let lang: Lang = opts.lang ?? "ja";
  let sessionId: string | null = opts.sessionId !== undefined ? opts.sessionId : "sess-1";
  let repoHarness: HarnessKind | null = opts.repoHarness !== undefined ? opts.repoHarness : "pi";
  let plainHttp = opts.plainHttp ?? false;
  let connected = opts.connected ?? true;
  let capabilities: HarnessKind[] = opts.capabilities ?? ["pi"];
  let activeRuns: ActiveRun[] = opts.activeRuns ?? [];
  let historyMessages: HistMessage[] = opts.historyMessages ?? [];
  let inactive = opts.inactive ?? false;

  const modelsMap: Record<HarnessKind, AiModel[]> = {
    ...DEFAULT_MODELS,
    ...(opts.modelsByHarness ?? {}),
  };
  const reloadHistory = vi.fn();
  const onOpenFile = vi.fn();
  const onFocusThread = vi.fn();
  const notify = vi.fn();

  transport.request.mockImplementation((type: string, data: unknown) => {
    if (type === "ai.models") {
      const h = (data as { harness: HarnessKind }).harness;
      const res: AiModelsResponse = { models: modelsMap[h] ?? [] };
      return Promise.resolve(res);
    }
    if (type === "ai.commands") {
      return Promise.resolve({ commands: opts.harnessCommands ?? [] });
    }
    if (type === "chat.send") {
      const res: ChatSendResponse = { runId: "run-1", harnessContextFresh: false };
      return Promise.resolve(res);
    }
    if (type === "chat.abort") {
      return Promise.resolve({});
    }
    if (type === "chat.compact") {
      return Promise.resolve({ runId: "run-c" });
    }
    return Promise.resolve({});
  });

  const chatOptions: ChatUiOptions = {
    transport,
    ...dom,
    getLang: () => lang,
    getSessionId: () => sessionId,
    getRepoHarness: () => repoHarness,
    isPlainHttp: () => plainHttp,
    isConnected: () => connected,
    getCapabilities: () => capabilities,
    getActiveRuns: () => activeRuns,
    getHistoryMessages: () => historyMessages,
    reloadHistory,
    onOpenFile,
    onFocusThread,
    ...(opts.useNativeNotification ? {} : { notify }),
    now: opts.now,
    isInactive: () => inactive,
    onSlashCommand: opts.onSlashCommand,
    getSlashSuggestions: opts.getSlashSuggestions,
    onHarnessSlashCommands: opts.onHarnessSlashCommands,
  };

  const controller = mountChatUi(chatOptions);

  return {
    dom,
    transport,
    controller,
    reloadHistory,
    onOpenFile,
    onFocusThread,
    notify,
    setConnected(v: boolean) {
      connected = v;
    },
    setPlainHttpFlag(v: boolean) {
      plainHttp = v;
      controller.setPlainHttp(v);
    },
    setLangFlag(v: Lang) {
      lang = v;
      controller.setLang(v);
    },
    setSessionFlag(id: string | null, h?: HarnessKind | null) {
      sessionId = id;
      if (h !== undefined) repoHarness = h;
      controller.setSession(id, h);
    },
    setHistory(msgs: HistMessage[]) {
      historyMessages = msgs;
    },
    setInactive(v: boolean) {
      inactive = v;
    },
    setCapabilities(caps: HarnessKind[]) {
      capabilities = caps;
    },
    setActiveRuns(runs: ActiveRun[]) {
      activeRuns = runs;
    },
  };
}

describe("Issue #17 web: チャット画面 (chat-ui.ts)", () => {
  let activeController: ChatUiController | null = null;
  const originalNotification = globalThis.Notification;
  const originalClipboard = navigator.clipboard;

  beforeEach(() => {
    localStorage.clear();
    sessionStorage.clear();
    document.body.innerHTML = "";
  });

  afterEach(() => {
    activeController?.destroy();
    activeController = null;
    vi.restoreAllMocks();
    Object.defineProperty(globalThis, "Notification", {
      configurable: true,
      writable: true,
      value: originalNotification,
    });
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: originalClipboard,
    });
  });

  describe("R1: 送信・停止・二重送信ガード・入力制御", () => {
    it("chat.send を正しいペイロードで送り runId を保持し、実行中は二重送信できず停止ボタンで chat.abort を送る", async () => {
      const ctx = setupChat();
      activeController = ctx.controller;
      await flushMicrotasks();

      ctx.dom.inputEl.value = "バグを直して";
      const ok = ctx.controller.submit("バグを直して");
      expect(ok).toBe(true);
      await flushMicrotasks();

      const sendCalls = ctx.transport.request.mock.calls.filter(([type]) => type === "chat.send");
      expect(sendCalls).toHaveLength(1);
      expect(sendCalls[0][1]).toEqual({
        sessionId: "sess-1",
        harness: "pi",
        model: "anthropic/claude-sonnet-4",
        effort: "medium",
        text: "バグを直して",
      });
      expect(ctx.controller.getActiveRunId()).toBe("run-1");

      // 二重送信ガード
      expect(ctx.controller.submit("2通目")).toBe(false);
      expect(
        ctx.transport.request.mock.calls.filter(([type]) => type === "chat.send"),
      ).toHaveLength(1);

      // 送信ボタンが「停止」になり、押すと chat.abort を送る
      expect(ctx.dom.sendBtn.disabled).toBe(false);
      expect(ctx.dom.sendBtn.getAttribute("aria-label")).toBe(t("ja", "chat.abort"));
      ctx.dom.sendBtn.click();
      await flushMicrotasks();

      const abortCalls = ctx.transport.request.mock.calls.filter(([type]) => type === "chat.abort");
      expect(abortCalls).toHaveLength(1);
      expect(abortCalls[0][1]).toEqual({ runId: "run-1" });
    });

    it("chat.send 応答前の停止でも runId 到着後に chat.abort を送り、chat.done(aborted) で待機状態に戻る", async () => {
      const ctx = setupChat();
      activeController = ctx.controller;
      await flushMicrotasks();

      let resolveSend!: (value: ChatSendResponse) => void;
      ctx.transport.request.mockImplementation((type: string, data: unknown) => {
        if (type === "chat.send") {
          return new Promise<ChatSendResponse>((res) => {
            resolveSend = res;
          });
        }
        if (type === "chat.abort") return Promise.resolve({});
        if (type === "ai.models") {
          const h = (data as { harness: HarnessKind }).harness;
          return Promise.resolve({ models: DEFAULT_MODELS[h] });
        }
        return Promise.resolve({});
      });

      expect(ctx.controller.submit("すぐ止めたい")).toBe(true);
      expect(ctx.controller.getActiveRunId()).toBeNull();

      // 応答前に停止を押す
      ctx.dom.sendBtn.click();
      expect(
        ctx.transport.request.mock.calls.filter(([type]) => type === "chat.abort"),
      ).toHaveLength(0);

      // chat.send が応答すると直ちに chat.abort を送る
      resolveSend({ runId: "run-early-abort", harnessContextFresh: false });
      await flushMicrotasks();

      const abortCalls = ctx.transport.request.mock.calls.filter(([type]) => type === "chat.abort");
      expect(abortCalls).toHaveLength(1);
      expect(abortCalls[0][1]).toEqual({ runId: "run-early-abort" });
      expect(ctx.controller.getActiveRunId()).toBe("run-early-abort");

      // chat.done(aborted) で状態が戻る
      const done: ChatDone = {
        sessionId: "sess-1",
        runId: "run-early-abort",
        status: "aborted",
        error: null,
        usage: null,
        truncated: false,
      };
      ctx.transport.emit(makeEnvelope("chat.done", done));

      expect(ctx.controller.getActiveRunId()).toBeNull();
      expect(ctx.dom.sendBtn.getAttribute("aria-label")).toBe(t("ja", "chat.send"));
    });

    it("! 始まり・空文字・IME 変換中・切断中は送信せず、下書きを残す", async () => {
      const ctx = setupChat();
      activeController = ctx.controller;
      await flushMicrotasks();

      // ! 始まりは送らない
      ctx.dom.inputEl.value = "!ls -la";
      expect(ctx.controller.submit("!ls -la")).toBe(false);
      expect(ctx.dom.inputEl.value).toBe("!ls -la");

      // 空・空白のみは送らない
      ctx.dom.inputEl.value = "   ";
      expect(ctx.controller.submit("   ")).toBe(false);

      // IME 変換中は送らない
      ctx.dom.inputEl.value = "にほんご";
      ctx.dom.inputEl.dispatchEvent(new Event("compositionstart"));
      expect(ctx.controller.submit("にほんご")).toBe(false);
      expect(ctx.dom.inputEl.value).toBe("にほんご");

      // Enter keydown with isComposing も送らない
      ctx.dom.inputEl.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Enter", isComposing: true, bubbles: true, cancelable: true }),
      );
      ctx.dom.inputEl.dispatchEvent(new Event("compositionend"));

      // 切断中は送らず下書きを残す
      ctx.setConnected(false);
      ctx.dom.inputEl.value = "切断中の下書き";
      expect(ctx.controller.submit("切断中の下書き")).toBe(false);
      expect(ctx.dom.inputEl.value).toBe("切断中の下書き");

      const sendCalls = ctx.transport.request.mock.calls.filter(([type]) => type === "chat.send");
      expect(sendCalls).toHaveLength(0);
    });

    it("/new は履歴を再読込し、/resume は最新会話の再開をホストへ依頼する", async () => {
      const ctx = setupChat();
      activeController = ctx.controller;
      await flushMicrotasks();

      ctx.dom.inputEl.value = "/new";
      expect(ctx.controller.submit("/new")).toBe(true);
      await flushMicrotasks();
      expect(ctx.transport.request).toHaveBeenCalledWith("chat.new", { sessionId: "sess-1" });
      expect(ctx.reloadHistory).toHaveBeenCalledTimes(1);
      expect(ctx.dom.inputEl.value).toBe("");
      expect(ctx.dom.composerEl.querySelector("[data-role=\"chat-slash-notice\"]")).toBeNull();

      expect(ctx.controller.submit("/resume")).toBe(true);
      await flushMicrotasks();
      expect(ctx.transport.request).toHaveBeenCalledWith("chat.resume", { sessionId: "sess-1", harness: "pi" });
      expect(ctx.dom.composerEl.querySelector("[data-role=\"chat-slash-notice\"]")).toBeNull();
      expect(ctx.transport.request.mock.calls.filter(([type]) => type === "chat.send")).toHaveLength(0);
    });

    it("スラッシュコマンドは AI へ送らず案内を出し、入力を消す（切断中でも実行できる）", async () => {
      const onSlashCommand = vi.fn((text: string) => (text.startsWith("/theme") ? "theme: dark" : null));
      const ctx = setupChat({ connected: false, onSlashCommand });
      activeController = ctx.controller;
      await flushMicrotasks();

      ctx.dom.inputEl.value = "/theme dark";
      expect(ctx.controller.submit("/theme dark")).toBe(true);
      expect(onSlashCommand).toHaveBeenCalledWith("/theme dark");
      expect(ctx.dom.inputEl.value).toBe("");
      expect(ctx.dom.composerEl.querySelector('[data-role="chat-slash-notice"]')?.textContent).toContain("theme: dark");
      expect(ctx.transport.request.mock.calls.filter(([type]) => type === "chat.send")).toHaveLength(0);
    });

    it("セッションの ai.commands を取って onHarnessSlashCommands へ渡す", async () => {
      const commands: AiCommand[] = [{ name: "skill:foo", description: "foo のスキル", source: "skill" }];
      const onHarnessSlashCommands = vi.fn();
      const ctx = setupChat({ harnessCommands: commands, onHarnessSlashCommands });
      activeController = ctx.controller;
      await flushMicrotasks();

      const calls = ctx.transport.request.mock.calls.filter(([type]) => type === "ai.commands");
      expect(calls.length).toBeGreaterThan(0);
      expect(calls[calls.length - 1][1]).toEqual({ sessionId: "sess-1", harness: "pi" });
      expect(onHarnessSlashCommands).toHaveBeenLastCalledWith(commands);
    });

    it("ai.commands が届く前に `/` を打っていても、届いたら候補を出す", async () => {
      const commands: AiCommand[] = [{ name: "skill:foo", description: "foo のスキル", source: "skill" }];
      let known: ReadonlyArray<AiCommand> = [];
      let resolveCommands: (v: { commands: AiCommand[] }) => void = () => {};
      const ctx = setupChat({
        onHarnessSlashCommands: (list) => {
          known = list;
        },
        getSlashSuggestions: (text) =>
          text.startsWith("/") ? known.map((c) => ({ insertText: `/${c.name} `, label: `/${c.name}` })) : [],
      });
      activeController = ctx.controller;
      const base = ctx.transport.request.getMockImplementation()!;
      ctx.transport.request.mockImplementation((type: string, data: unknown) =>
        type === "ai.commands" ? new Promise((r) => (resolveCommands = r)) : base(type, data),
      );
      ctx.controller.setSession("sess-2", "pi");
      await flushMicrotasks();

      const menu = () => ctx.dom.composerEl.querySelector('[data-role="chat-slash-menu"]') as HTMLElement;
      ctx.dom.inputEl.value = "/";
      ctx.dom.inputEl.dispatchEvent(new Event("input"));
      expect(menu().hidden).toBe(true);

      resolveCommands({ commands });
      await flushMicrotasks();
      expect(menu().hidden).toBe(false);
      expect(menu().querySelectorAll('[data-role="chat-slash-item"]')).toHaveLength(1);
    });

    it("`/` を入力すると候補が出て、↑↓と Enter で選べる（途中なら送信ではなく補完）", async () => {
      const suggestions = [
        { insertText: "/lang ", label: "/lang ja|en", detail: "言語" },
        { insertText: "/theme ", label: "/theme light|dark|system", detail: "外観" },
      ];
      const ctx = setupChat({ getSlashSuggestions: (text) => (text.startsWith("/") ? suggestions : []) });
      activeController = ctx.controller;
      await flushMicrotasks();

      const menu = () => ctx.dom.composerEl.querySelector('[data-role="chat-slash-menu"]') as HTMLElement;
      ctx.dom.inputEl.value = "/";
      ctx.dom.inputEl.dispatchEvent(new Event("input"));
      expect(menu().hidden).toBe(false);
      expect(menu().querySelectorAll('[data-role="chat-slash-item"]')).toHaveLength(2);
      expect(ctx.dom.inputEl.getAttribute("aria-expanded")).toBe("true");
      expect(menu().textContent).toContain("/lang ja|en");

      // ↓で2つ目へ、Enter で補完（送信ではない）
      ctx.dom.inputEl.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }));
      expect(menu().children[1].getAttribute("aria-selected")).toBe("true");
      ctx.dom.inputEl.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
      expect(ctx.dom.inputEl.value).toBe("/theme ");
      expect(ctx.transport.request.mock.calls.filter(([type]) => type === "chat.send")).toHaveLength(0);
    });

    it("候補はクリックでも選べて、Esc で閉じ、入力し直すと再び出る", async () => {
      const suggestions = [
        { insertText: "/help", label: "/help", detail: "使い方" },
        { insertText: "/lang en", label: "/lang en", detail: "現在の設定" },
      ];
      const ctx = setupChat({ getSlashSuggestions: (text) => (text.startsWith("/") ? suggestions : []) });
      activeController = ctx.controller;
      await flushMicrotasks();
      const menu = () => ctx.dom.composerEl.querySelector('[data-role="chat-slash-menu"]') as HTMLElement;

      ctx.dom.inputEl.value = "/";
      ctx.dom.inputEl.dispatchEvent(new Event("input"));
      expect(menu().hidden).toBe(false);

      ctx.dom.inputEl.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
      expect(menu().hidden).toBe(true);

      // 入力し直すと再び出る
      ctx.dom.inputEl.value = "/h";
      ctx.dom.inputEl.dispatchEvent(new Event("input"));
      expect(menu().hidden).toBe(false);

      // クリック（mousedown）で2つ目を選ぶ
      const second = menu().children[1] as HTMLElement;
      second.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, cancelable: true }));
      expect(ctx.dom.inputEl.value).toBe("/lang en");
    });

    it("入力が候補と完全一致したら Enter は送信（スラッシュコマンド実行）になる", async () => {
      const onSlashCommand = vi.fn((text: string) => (text === "/help" ? "help text" : null));
      const ctx = setupChat({
        connected: false,
        onSlashCommand,
        getSlashSuggestions: (text) => (text === "/help" ? [{ insertText: "/help", label: "/help" }] : []),
      });
      activeController = ctx.controller;
      await flushMicrotasks();

      ctx.dom.inputEl.value = "/help";
      ctx.dom.inputEl.dispatchEvent(new Event("input"));
      ctx.dom.inputEl.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
      expect(onSlashCommand).toHaveBeenCalledWith("/help");
      expect(ctx.dom.inputEl.value).toBe("");
      expect(ctx.dom.composerEl.querySelector('[data-role="chat-slash-notice"]')?.textContent).toContain("help text");
    });

    it("スラッシュハンドラが null を返す入力は通常どおり AI へ送る", async () => {
      const ctx = setupChat({ onSlashCommand: () => null });
      activeController = ctx.controller;
      await flushMicrotasks();

      ctx.dom.inputEl.value = "/usr/bin の意味は?";
      expect(ctx.controller.submit("/usr/bin の意味は?")).toBe(true);
      await flushMicrotasks();
      expect(ctx.transport.request.mock.calls.filter(([type]) => type === "chat.send")).toHaveLength(1);
    });
  });

  describe("R2: ストリーミング描画・1秒以内・Thinking・XSS防止・状態表示・ファイル遷移", () => {
    it("ストリーミング中に edit の後で同じパスの file_edit が届いたら、直前の作業の行を消してカードだけにする", async () => {
      const ctx = setupChat();
      activeController = ctx.controller;
      await flushMicrotasks();
      ctx.controller.submit("README を直して");
      await flushMicrotasks();

      const chunk = (part: Part): ChatChunk => ({ sessionId: "sess-1", runId: "run-1", part });
      const edit = (state: ToolState): Part => ({ kind: "tool", toolId: "e1", name: "edit", summary: "README.md", state });
      ctx.transport.emit(makeEnvelope("chat.chunk", chunk(edit("running"))));
      expect(ctx.dom.threadEl.querySelectorAll('[data-part-kind="tool"]')).toHaveLength(1);
      ctx.transport.emit(makeEnvelope("chat.chunk", chunk(edit("done"))));
      ctx.transport.emit(
        makeEnvelope("chat.chunk", chunk({ kind: "file_edit", path: "README.md", added: 1, removed: 0 })),
      );
      expect(ctx.dom.threadEl.querySelectorAll('[data-part-kind="tool"]')).toHaveLength(0);
      expect(ctx.dom.threadEl.querySelectorAll('[data-part-kind="file_edit"]')).toHaveLength(1);

      // 別のパスの file_edit では、作業の行を残す
      ctx.transport.emit(
        makeEnvelope("chat.chunk", chunk({ kind: "tool", toolId: "e2", name: "edit", summary: "a.ts", state: "done" })),
      );
      ctx.transport.emit(
        makeEnvelope("chat.chunk", chunk({ kind: "file_edit", path: "b.ts", added: 2, removed: 1 })),
      );
      expect(ctx.dom.threadEl.querySelectorAll('[data-part-kind="tool"]')).toHaveLength(1);
    });

    it("chat.chunk 到着から 1 秒以内に反映し、text 追記・同一 toolId 上書き・file_edit 追記・file_edit クリックで onOpenFile を呼ぶ", async () => {
      const ctx = setupChat();
      activeController = ctx.controller;
      await flushMicrotasks();

      ctx.controller.submit("ファイル直して");
      await flushMicrotasks();

      // Thinking 表示が出ている
      expect(ctx.dom.threadEl.querySelector(".thinking")).toBeTruthy();
      expect(ctx.dom.threadEl.textContent).toContain(t("ja", "chat.thinking"));

      // text 追記
      const t0 = performance.now();
      const c1: ChatChunk = {
        sessionId: "sess-1",
        runId: "run-1",
        part: { kind: "text", text: "こんにちは" },
      };
      ctx.transport.emit(makeEnvelope("chat.chunk", c1));
      // emit 直後（await なし）で DOM に反映されていること
      expect(ctx.dom.threadEl.querySelector(".hist-part-text")?.textContent).toBe("こんにちは");
      const c2: ChatChunk = {
        sessionId: "sess-1",
        runId: "run-1",
        part: { kind: "text", text: "世界" },
      };
      ctx.transport.emit(makeEnvelope("chat.chunk", c2));
      const elapsed = performance.now() - t0;
      expect(elapsed).toBeLessThan(1000);

      const textParts = ctx.dom.threadEl.querySelectorAll(".hist-part-text");
      expect(textParts).toHaveLength(1);
      expect(textParts[0].textContent).toBe("こんにちは世界");

      // tool は同じ toolId を state ごとに上書き
      const tRunning: ChatChunk = {
        sessionId: "sess-1",
        runId: "run-1",
        part: { kind: "tool", toolId: "tool-1", name: "bash", summary: "npm test", state: "running" },
      };
      ctx.transport.emit(makeEnvelope("chat.chunk", tRunning));
      let toolEls = ctx.dom.threadEl.querySelectorAll<HTMLElement>('[data-tool-id="tool-1"]');
      expect(toolEls).toHaveLength(1);
      expect(toolEls[0].dataset.toolState).toBe("running");

      const tDone: ChatChunk = {
        sessionId: "sess-1",
        runId: "run-1",
        part: { kind: "tool", toolId: "tool-1", name: "bash", summary: "npm test (ok)", state: "done" },
      };
      ctx.transport.emit(makeEnvelope("chat.chunk", tDone));
      toolEls = ctx.dom.threadEl.querySelectorAll<HTMLElement>('[data-tool-id="tool-1"]');
      expect(toolEls).toHaveLength(1);
      expect(toolEls[0].dataset.toolState).toBe("done");
      expect(toolEls[0].textContent).toContain("npm test (ok)");

      // file_edit は追記され、ファイル名クリックで onOpenFile(path) を呼ぶ
      const fe1: ChatChunk = {
        sessionId: "sess-1",
        runId: "run-1",
        part: { kind: "file_edit", path: "src/app.ts", added: 10, removed: 2 },
      };
      const fe2: ChatChunk = {
        sessionId: "sess-1",
        runId: "run-1",
        part: { kind: "file_edit", path: "src/util.ts", added: 3, removed: 1 },
      };
      ctx.transport.emit(makeEnvelope("chat.chunk", fe1));
      ctx.transport.emit(makeEnvelope("chat.chunk", fe2));

      const fileBtns = ctx.dom.threadEl.querySelectorAll<HTMLButtonElement>("button.diff-file");
      expect(fileBtns).toHaveLength(2);
      fileBtns[0].click();
      expect(ctx.onOpenFile).toHaveBeenCalledWith("src/app.ts");
    });

    it("<script> や <img onerror> を含む AI 出力・コマンド・パスが HTML 要素にならず文字列として描画される", async () => {
      const ctx = setupChat();
      activeController = ctx.controller;
      await flushMicrotasks();

      ctx.controller.submit("xss test");
      await flushMicrotasks();

      const parts: Part[] = [
        { kind: "text", text: '<script>window.__xss=1</script><img src=x onerror="window.__xss=2">' },
        { kind: "tool", toolId: "t-xss", name: "<b>sh</b>", summary: "<img src=x onerror=alert(1)>", state: "done" },
        { kind: "file_edit", path: "<script>evil.ts</script>", added: 1, removed: 0 },
      ];
      for (const part of parts) {
        ctx.transport.emit(
          makeEnvelope("chat.chunk", { sessionId: "sess-1", runId: "run-1", part } satisfies ChatChunk),
        );
      }

      expect(ctx.dom.threadEl.querySelector("script")).toBeNull();
      expect(ctx.dom.threadEl.querySelector("img")).toBeNull();
      expect(ctx.dom.threadEl.textContent).toContain("<script>window.__xss=1</script>");
      expect(ctx.dom.threadEl.textContent).toContain('<img src=x onerror="window.__xss=2">');
      expect(ctx.dom.threadEl.textContent).toContain("<script>evil.ts</script>");
    });

    it("chat.done の completed / aborted / failed と chat.done.error を正しく表示する", async () => {
      const ctx = setupChat();
      activeController = ctx.controller;
      await flushMicrotasks();

      // 1) aborted
      ctx.controller.submit("run 1");
      await flushMicrotasks();
      ctx.transport.emit(
        makeEnvelope("chat.done", {
          sessionId: "sess-1",
          runId: "run-1",
          status: "aborted",
          error: null,
          usage: null,
          truncated: false,
        } satisfies ChatDone),
      );
      expect(ctx.dom.threadEl.querySelector(".thinking")).toBeNull();
      expect(ctx.dom.composerEl.textContent).toContain(t("ja", "chat.statusAborted"));

      // 2) failed + error
      ctx.transport.request.mockImplementation((type: string) => {
        if (type === "chat.send") return Promise.resolve({ runId: "run-2", harnessContextFresh: false });
        return Promise.resolve({});
      });
      ctx.controller.submit("run 2");
      await flushMicrotasks();
      const errBody: ErrorBody = {
        code: "INTERNAL",
        message: "raw host failure <script>x</script>",
        details: null,
      };
      ctx.transport.emit(
        makeEnvelope("chat.done", {
          sessionId: "sess-1",
          runId: "run-2",
          status: "failed",
          error: errBody,
          usage: null,
          truncated: false,
        } satisfies ChatDone),
      );
      expect(ctx.dom.composerEl.textContent).toContain(t("ja", "chat.statusFailed"));
      expect(ctx.dom.composerEl.textContent).toContain(t("ja", "error.internal"));
      expect(ctx.dom.composerEl.querySelector("script")).toBeNull();

      // 3) completed はエラー表示をクリアする
      ctx.transport.request.mockImplementation((type: string) => {
        if (type === "chat.send") return Promise.resolve({ runId: "run-3", harnessContextFresh: false });
        return Promise.resolve({});
      });
      ctx.controller.submit("run 3");
      await flushMicrotasks();
      ctx.transport.emit(
        makeEnvelope("chat.done", {
          sessionId: "sess-1",
          runId: "run-3",
          status: "completed",
          error: null,
          usage: null,
          truncated: false,
        } satisfies ChatDone),
      );
      expect(ctx.dom.composerEl.textContent).not.toContain(t("ja", "chat.statusFailed"));
      expect(ctx.dom.composerEl.textContent).not.toContain(t("ja", "chat.statusAborted"));
    });
  });

  describe("R3: ハーネス・モデル・エフォートの 3 段メニューと永続化", () => {
    it("ai.models から 2 段メニューを組み立て、efforts が空なら effort 段を隠して effort: null にし、Pi の provider/モデル名 を別段に分けず、正式なモデル名で表示する", async () => {
      const ctx = setupChat({ repoHarness: "pi" });
      activeController = ctx.controller;
      await flushMicrotasks();

      expect(ctx.controller.getSelection()).toEqual({
        harness: "pi",
        model: "anthropic/claude-sonnet-4",
        effort: "medium",
      });
      // 欄には ID ではなく name を出す
      expect(ctx.dom.modelTextEl.textContent).toBe("Claude Sonnet 4");
      expect(ctx.dom.effortBtn.title).toContain("Pi · Claude Sonnet 4");
      expect(ctx.dom.effortTextEl.textContent).toBe(t("ja", "chat.effortMedium"));

      // メニューを開く
      ctx.dom.effortBtn.click();
      expect(ctx.dom.effortMenu.hidden).toBe(false);

      // Pi のモデル id はそのままモデル一覧にあり、プロバイダ段は増えない
      const modelButtons = ctx.dom.effortMenu.querySelectorAll<HTMLButtonElement>("[data-model]");
      expect(Array.from(modelButtons).map((b) => b.dataset.model)).toEqual([
        "anthropic/claude-sonnet-4",
        "openai/gpt-4.1-mini",
      ]);
      expect(ctx.dom.effortMenu.querySelector("[data-provider]")).toBeNull();
      // メニューの項目は name で並べ、ID は title に出す
      const names = Array.from(ctx.dom.effortMenu.querySelectorAll<HTMLElement>('[data-harness="pi"] [data-model] .name'));
      expect(names.map((n) => n.textContent)).toEqual(["Claude Sonnet 4", "openai/gpt-4.1-mini"]);
      expect(names[0].title).toBe("anthropic/claude-sonnet-4");

      // efforts: [] のモデルを選ぶと effort 段が隠れ effort: null
      const miniBtn = ctx.dom.effortMenu.querySelector<HTMLButtonElement>(
        '[data-model="openai/gpt-4.1-mini"]',
      )!;
      miniBtn.click();

      expect(ctx.controller.getSelection()).toEqual({
        harness: "pi",
        model: "openai/gpt-4.1-mini",
        effort: null,
      });
      const effortSection = ctx.dom.effortMenu.querySelector<HTMLElement>('[data-section="effort"]');
      expect(effortSection?.hidden).toBe(true);
      expect(ctx.dom.effortTextEl.textContent).toBe("");
    });

    it("モデルの欄にハーネスごとの見出しとモデルを並べ、選んだハーネス・モデル・effort をスレッドごとに localStorage['remoru.chat'] へ保存・復元する", async () => {
      const ctx = setupChat({
        sessionId: "sess-1",
        repoHarness: "pi",
        capabilities: ["pi", "claude-code", "antigravity"],
      });
      activeController = ctx.controller;
      await flushMicrotasks();

      ctx.dom.effortBtn.click();
      // Pi・Claude Code・Antigravity の見出しの下に、それぞれのモデルが並ぶ
      const groups = Array.from(ctx.dom.effortMenu.querySelectorAll<HTMLElement>(".effort-group"));
      expect(groups.map((g) => g.querySelector(".effort-title")?.textContent)).toEqual([
        "Pi",
        "Claude Code",
        "Antigravity",
      ]);
      expect(
        Array.from(groups[1].querySelectorAll<HTMLButtonElement>("[data-model]")).map((b) => b.dataset.model),
      ).toEqual(["opus", "haiku"]);
      expect(
        Array.from(groups[2].querySelectorAll<HTMLButtonElement>("[data-model]")).map((b) => b.dataset.model),
      ).toEqual(["gemini-4-neon", "gemini-pro-orchestrator-neon"]);
      expect(ctx.controller.getSelection()?.harness).toBe("pi");

      // Claude Code の opus を選ぶとハーネスも Claude Code になり、effort はいまの段を引き継ぐ（medium）
      groups[1].querySelector<HTMLButtonElement>('[data-model="opus"]')!.click();
      expect(ctx.controller.getSelection()).toEqual({ harness: "claude-code", model: "opus", effort: "medium" });
      expect(
        ctx.dom.effortMenu.querySelector('[data-harness="claude-code"][data-model="opus"]')?.getAttribute("aria-checked"),
      ).toBe("true");
      expect(
        ctx.dom.effortMenu
          .querySelector('[data-harness="pi"][data-model="anthropic/claude-sonnet-4"]')
          ?.getAttribute("aria-checked"),
      ).toBe("false");
      // スラッシュコマンドは Claude Code のものを取り直す
      const cmdCalls = ctx.transport.request.mock.calls.filter(([type]) => type === "ai.commands");
      expect(cmdCalls[cmdCalls.length - 1][1]).toEqual({ sessionId: "sess-1", harness: "claude-code" });

      // effort を high に変更
      ctx.dom.effortMenu.querySelector<HTMLButtonElement>('[data-effort="high"]')!.click();
      const saved = JSON.parse(localStorage.getItem("remoru.chat") || "{}");
      expect(saved["sess-1"]).toEqual({ harness: "claude-code", model: "opus", effort: "high" });

      // 別スレッドはリポジトリの既定（Pi）から始まり、戻すと sess-1 の選択が復元される
      ctx.setSessionFlag("sess-2", "pi");
      await flushMicrotasks();
      expect(ctx.controller.getSelection()).toEqual({
        harness: "pi",
        model: "anthropic/claude-sonnet-4",
        effort: "medium",
      });

      ctx.setSessionFlag("sess-1", "pi");
      await flushMicrotasks();
      expect(ctx.controller.getSelection()).toEqual({ harness: "claude-code", model: "opus", effort: "high" });
    });

    it("選んでいたハーネスのモデルが無いときは、モデルのあるハーネスへ移る", async () => {
      localStorage.setItem(
        "remoru.chat",
        JSON.stringify({ "sess-1": { harness: "claude-code", model: "opus", effort: "high" } }),
      );
      const ctx = setupChat({
        sessionId: "sess-1",
        repoHarness: "pi",
        capabilities: ["pi", "claude-code"],
        modelsByHarness: { "claude-code": [] },
      });
      activeController = ctx.controller;
      await flushMicrotasks();
      expect(ctx.controller.getSelection()?.harness).toBe("pi");
      ctx.dom.effortBtn.click();
      const cc = ctx.dom.effortMenu.querySelector<HTMLElement>('.effort-group[data-harness="claude-code"]');
      expect(cc?.querySelector(".effort-empty")?.textContent).toBe("モデルがありません");
    });

    it("モデルごとに使える effort だけを出し、切り替え時は Pi と同じ規則で寄せる", async () => {
      const ctx = setupChat({
        sessionId: "sess-1",
        repoHarness: "pi",
        modelsByHarness: {
          pi: [
            { id: "p/a", name: "p/a", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
            {
              id: "p/b",
              name: "p/b",
              efforts: ["minimal", "low", "medium", "high", "xhigh", "max"],
              defaultEffort: "medium",
            },
            { id: "p/c", name: "p/c", efforts: ["low", "high"], defaultEffort: "high" },
          ],
        },
      });
      activeController = ctx.controller;
      await flushMicrotasks();
      expect(ctx.controller.getSelection()).toEqual({ harness: "pi", model: "p/a", effort: "medium" });

      ctx.dom.effortBtn.click();
      const effortIds = () =>
        Array.from(ctx.dom.effortMenu.querySelectorAll<HTMLButtonElement>("[data-effort]")).map(
          (b) => b.dataset.effort,
        );
      expect(effortIds()).toEqual(["low", "medium", "high"]);

      // high を選んでから b へ切り替えても、使える段なのでそのまま維持される
      ctx.dom.effortMenu.querySelector<HTMLButtonElement>('[data-effort="high"]')!.click();
      ctx.dom.effortMenu.querySelector<HTMLButtonElement>('[data-model="p/b"]')!.click();
      expect(effortIds()).toEqual(["minimal", "low", "medium", "high", "xhigh", "max"]);
      expect(ctx.controller.getSelection()).toEqual({ harness: "pi", model: "p/b", effort: "high" });

      // xhigh を選んで c へ切り替えると使えないので、上位に無ければ下位の近い段（high）へ寄る
      ctx.dom.effortMenu.querySelector<HTMLButtonElement>('[data-effort="xhigh"]')!.click();
      ctx.dom.effortMenu.querySelector<HTMLButtonElement>('[data-model="p/c"]')!.click();
      expect(effortIds()).toEqual(["low", "high"]);
      expect(ctx.controller.getSelection()).toEqual({ harness: "pi", model: "p/c", effort: "high" });
      expect(ctx.dom.effortTextEl.textContent).toBe(t("ja", "chat.effortHigh"));
    });

    it("実行中に別スレッドへ切り替えても run を破棄せず、戻ると停止ボタンが復元される", async () => {
      const ctx = setupChat({ sessionId: "sess-1", repoHarness: "pi" });
      activeController = ctx.controller;
      await flushMicrotasks();

      ctx.controller.submit("長い作業");
      await flushMicrotasks();
      expect(ctx.dom.sendBtn.dataset.action).toBe("chat-abort");

      ctx.setSessionFlag("sess-2", "pi");
      await flushMicrotasks();
      expect(ctx.dom.sendBtn.dataset.action).toBe("send");

      ctx.setSessionFlag("sess-1", "pi");
      await flushMicrotasks();
      expect(ctx.dom.sendBtn.dataset.action).toBe("chat-abort");
    });

    it("壊れた remoru.chat JSON は無視して既定値に戻し、シェルモードでは #effort を隠す", async () => {
      localStorage.setItem("remoru.chat", "{invalid-json");
      const ctx = setupChat({ sessionId: "sess-1", repoHarness: "pi" });
      activeController = ctx.controller;
      await flushMicrotasks();

      expect(ctx.controller.getSelection()).toEqual({
        harness: "pi",
        model: "anthropic/claude-sonnet-4",
        effort: "medium",
      });

      // シェルモードで非表示
      ctx.dom.effortBtn.click();
      expect(ctx.dom.effortMenu.hidden).toBe(false);

      ctx.dom.inputEl.value = "!git status";
      ctx.dom.inputEl.dispatchEvent(new Event("input", { bubbles: true }));
      expect(ctx.dom.effortEl.hidden).toBe(true);
      expect(ctx.dom.effortMenu.hidden).toBe(true);

      // 通常入力に戻すと再表示
      ctx.dom.inputEl.value = "こんにちは";
      ctx.dom.inputEl.dispatchEvent(new Event("input", { bubbles: true }));
      expect(ctx.dom.effortEl.hidden).toBe(false);
    });
  });

  describe("R4: 初めて使うハーネスの警告", () => {
    it("HARNESS_UNAVAILABLE で失敗を出し、自動切替・自動再送しない", async () => {
      const ctx = setupChat({ repoHarness: "pi" });
      activeController = ctx.controller;
      await flushMicrotasks();

      ctx.transport.request.mockImplementation((type: string) => {
        if (type === "chat.send") {
          return Promise.reject({
            code: "HARNESS_UNAVAILABLE",
            message: "unavailable",
            details: null,
          } satisfies ErrorBody);
        }
        return Promise.resolve({});
      });

      ctx.controller.submit("試す");
      await flushMicrotasks();

      expect(ctx.dom.composerEl.textContent).toContain(t("ja", "error.harnessUnavailable"));
      expect(ctx.dom.composerEl.querySelector('[data-action="open-signin"]')).toBeNull();
      // ハーネスは自動で切り替わらず、自動再送もしない
      expect(ctx.controller.getSelection()?.harness).toBe("pi");
      expect(
        ctx.transport.request.mock.calls.filter(([type]) => type === "chat.send"),
      ).toHaveLength(1);
    });

    it("履歴に AI の発言が無いスレッドでもハーネス未記憶の警告は出さない", async () => {
      const ctx = setupChat({
        repoHarness: "pi",
        historyMessages: [makeMessage(1, { role: "user", kind: "shell", harness: null })],
      });
      activeController = ctx.controller;
      await flushMicrotasks();

      // 履歴にはシェルの実行しか無い（pi が無い）が、警告は出さない
      expect(ctx.dom.composerEl.querySelector('[data-role="chat-harness-fresh"]')).toBeNull();

      // chat.send 応答が harnessContextFresh: false でも警告は出さない
      ctx.transport.request.mockImplementation((type: string, data: unknown) => {
        if (type === "ai.models") {
          const h = (data as { harness: HarnessKind }).harness;
          return Promise.resolve({ models: DEFAULT_MODELS[h] ?? [] });
        }
        if (type === "chat.send") {
          return Promise.resolve({ runId: "run-1", harnessContextFresh: false } satisfies ChatSendResponse);
        }
        return Promise.resolve({});
      });
      ctx.controller.submit("続き");
      await flushMicrotasks();
      expect(ctx.dom.composerEl.querySelector('[data-role="chat-harness-fresh"]')).toBeNull();

      // 完了後、今度は履歴に pi がある状態で推定 false だが応答が true のケース
      ctx.transport.emit(
        makeEnvelope("chat.done", {
          sessionId: "sess-1",
          runId: "run-1",
          status: "completed",
          error: null,
          usage: null,
          truncated: false,
        } satisfies ChatDone),
      );
      ctx.setHistory([makeMessage(1, { harness: "pi" })]);
      ctx.setSessionFlag("sess-2", "pi");
      await flushMicrotasks();

      expect(ctx.dom.composerEl.querySelector('[data-role="chat-harness-fresh"]')).toBeNull();
      ctx.transport.request.mockImplementation((type: string, data: unknown) => {
        if (type === "ai.models") {
          const h = (data as { harness: HarnessKind }).harness;
          return Promise.resolve({ models: DEFAULT_MODELS[h] ?? [] });
        }
        if (type === "chat.send") {
          return Promise.resolve({ runId: "run-2", harnessContextFresh: true } satisfies ChatSendResponse);
        }
        return Promise.resolve({});
      });
      expect(ctx.controller.submit("新しいコンテキスト")).toBe(true);
      await flushMicrotasks();
      expect(ctx.dom.composerEl.querySelector('[data-role="chat-harness-fresh"]')).toBeNull();
    });
  });

  describe("R5: ブラウザ通知（非アクティブ時・重複なし・再同期除外・HTTPS限定）", () => {
    it("非アクティブ時のみ completed / failed を runId ごとに 1 回通知し、クリックで onFocusThread を呼ぶ", async () => {
      const ctx = setupChat({ inactive: false });
      activeController = ctx.controller;
      await flushMicrotasks();

      // アクティブ時は通知しない
      ctx.controller.submit("active run");
      await flushMicrotasks();
      ctx.transport.emit(
        makeEnvelope("chat.done", {
          sessionId: "sess-1",
          runId: "run-1",
          status: "completed",
          error: null,
          usage: null,
          truncated: false,
        } satisfies ChatDone),
      );
      expect(ctx.notify).not.toHaveBeenCalled();

      // 非アクティブ時に completed → 1 回だけ通知
      ctx.setInactive(true);
      ctx.transport.request.mockImplementation((type: string) => {
        if (type === "chat.send") return Promise.resolve({ runId: "run-2", harnessContextFresh: false });
        return Promise.resolve({});
      });
      ctx.controller.submit("bg run");
      await flushMicrotasks();

      const done2: ChatDone = {
        sessionId: "sess-1",
        runId: "run-2",
        status: "completed",
        error: null,
        usage: null,
        truncated: false,
      };
      ctx.transport.emit(makeEnvelope("chat.done", done2));
      ctx.transport.emit(makeEnvelope("chat.done", done2)); // 同一 runId の重複

      expect(ctx.notify).toHaveBeenCalledTimes(1);
      const [title, body, onClick] = ctx.notify.mock.calls[0] as [string, string, () => void];
      expect(title).toBe(t("ja", "chat.notificationTitle"));
      expect(body).toContain("sess-1");
      onClick();
      expect(ctx.onFocusThread).toHaveBeenCalledTimes(1);

      // failed も通知する
      ctx.transport.request.mockImplementation((type: string) => {
        if (type === "chat.send") return Promise.resolve({ runId: "run-3", harnessContextFresh: false });
        return Promise.resolve({});
      });
      ctx.controller.submit("fail run");
      await flushMicrotasks();
      ctx.transport.emit(
        makeEnvelope("chat.done", {
          sessionId: "sess-1",
          runId: "run-3",
          status: "failed",
          error: { code: "INTERNAL", message: "err", details: null },
          usage: null,
          truncated: false,
        } satisfies ChatDone),
      );
      expect(ctx.notify).toHaveBeenCalledTimes(2);
    });

    it("aborted・conn.resync 再送の chat.done・shell.exit・cloneProgress・平文 HTTP では通知しない", async () => {
      const ctx = setupChat({ inactive: true });
      activeController = ctx.controller;
      await flushMicrotasks();

      // aborted は通知しない
      ctx.controller.submit("abort me");
      await flushMicrotasks();
      ctx.transport.emit(
        makeEnvelope("chat.done", {
          sessionId: "sess-1",
          runId: "run-1",
          status: "aborted",
          error: null,
          usage: null,
          truncated: false,
        } satisfies ChatDone),
      );
      expect(ctx.notify).not.toHaveBeenCalled();

      // このページで開始していない runId（conn.resync の再送）は通知しない
      ctx.transport.emit(
        makeEnvelope("chat.done", {
          sessionId: "sess-1",
          runId: "run-resync-old",
          status: "completed",
          error: null,
          usage: null,
          truncated: false,
        } satisfies ChatDone),
      );
      expect(ctx.notify).not.toHaveBeenCalled();

      // 再接続後、conn.welcome.activeRuns に含まれない runId の再送 chat.done も通知しない
      ctx.transport.request.mockImplementation((type: string) => {
        if (type === "chat.send") return Promise.resolve({ runId: "run-lost", harnessContextFresh: false });
        if (type === "ai.models") return Promise.resolve({ models: DEFAULT_MODELS.pi });
        return Promise.resolve({});
      });
      ctx.controller.submit("disconnect during run");
      await flushMicrotasks();
      const welcome: ConnWelcome = {
        hostVersion: "0.1.0",
        currentSeq: 20,
        capabilities: ["pi"],
        activeRuns: [],
      };
      ctx.transport.emit(makeEnvelope("conn.welcome", welcome));
      ctx.transport.emit(
        makeEnvelope("chat.done", {
          sessionId: "sess-1",
          runId: "run-lost",
          status: "completed",
          error: null,
          usage: null,
          truncated: false,
        } satisfies ChatDone),
      );
      expect(ctx.notify).not.toHaveBeenCalled();

      // shell.exit / repo.cloneProgress は通知しない
      ctx.transport.emit(
        makeEnvelope("shell.exit", {
          sessionId: "sess-1",
          runId: "sh-1",
          status: "exited",
          exitCode: 0,
          truncated: false,
        }),
      );
      ctx.transport.emit(
        makeEnvelope("repo.cloneProgress", {
          repoId: "r-1",
          phase: "done",
          receivedBytes: 100,
          message: null,
        }),
      );
      expect(ctx.notify).not.toHaveBeenCalled();

      // 平文 HTTP では通知しない
      ctx.setPlainHttpFlag(true);
      ctx.transport.request.mockImplementation((type: string) => {
        if (type === "chat.send") return Promise.resolve({ runId: "run-http", harnessContextFresh: false });
        return Promise.resolve({});
      });
      ctx.controller.submit("plain http");
      await flushMicrotasks();
      ctx.transport.emit(
        makeEnvelope("chat.done", {
          sessionId: "sess-1",
          runId: "run-http",
          status: "completed",
          error: null,
          usage: null,
          truncated: false,
        } satisfies ChatDone),
      );
      expect(ctx.notify).not.toHaveBeenCalled();
    });

    it("Notification API を直接使うとき、HTTPS で初回に許可を求め、許可済みなら通知を作成する", async () => {
      const created: Array<{ title: string; options?: NotificationOptions; onclick: (() => void) | null }> = [];
      const requestPermission = vi.fn().mockImplementation(async () => {
        FakeNotification.permission = "granted";
        return "granted" as NotificationPermission;
      });
      class FakeNotification {
        static permission: NotificationPermission = "default";
        static requestPermission = requestPermission;
        onclick: (() => void) | null = null;
        close = vi.fn();
        constructor(title: string, options?: NotificationOptions) {
          const rec = { title, options, onclick: null as (() => void) | null };
          created.push(rec);
          Object.defineProperty(this, "onclick", {
            get: () => rec.onclick,
            set: (fn) => {
              rec.onclick = fn;
            },
          });
        }
      }
      Object.defineProperty(globalThis, "Notification", {
        configurable: true,
        writable: true,
        value: FakeNotification,
      });

      const ctx = setupChat({ inactive: true, useNativeNotification: true, plainHttp: false });
      activeController = ctx.controller;
      await flushMicrotasks();

      ctx.controller.submit("hello native notify");
      await flushMicrotasks();
      expect(requestPermission).toHaveBeenCalledTimes(1);

      ctx.transport.emit(
        makeEnvelope("chat.done", {
          sessionId: "sess-1",
          runId: "run-1",
          status: "completed",
          error: null,
          usage: null,
          truncated: false,
        } satisfies ChatDone),
      );
      await flushMicrotasks();

      expect(created).toHaveLength(1);
      expect(created[0].title).toBe(t("ja", "chat.notificationTitle"));
      created[0].onclick?.();
      expect(ctx.onFocusThread).toHaveBeenCalledTimes(1);
    });
  });

  describe("R6: activeRuns 復元・truncated・ライブカードと履歴の重複回避", () => {
    it("conn.welcome.activeRuns の chat を実行中として復元し、chat.done 後にライブカードを削除してから reloadHistory を呼ぶ", async () => {
      const ctx = setupChat();
      activeController = ctx.controller;
      await flushMicrotasks();

      const welcome: ConnWelcome = {
        hostVersion: "0.1.0",
        currentSeq: 10,
        capabilities: ["pi"],
        activeRuns: [{ runId: "run-restored", sessionId: "sess-1", kind: "chat" }],
      };
      ctx.transport.emit(makeEnvelope("conn.welcome", welcome));
      await flushMicrotasks();

      expect(ctx.controller.getActiveRunId()).toBe("run-restored");
      expect(ctx.dom.sendBtn.getAttribute("aria-label")).toBe(t("ja", "chat.abort"));
      const liveCard = ctx.dom.threadEl.querySelector<HTMLElement>(
        'div.msg-ai[data-chat-live="1"][data-run-id="run-restored"]',
      );
      expect(liveCard).toBeTruthy();

      // reloadHistory 呼び出し時点で既にライブカードが DOM から消えていることを検証
      let liveCountDuringReload = -1;
      ctx.reloadHistory.mockImplementation(() => {
        liveCountDuringReload = ctx.dom.threadEl.querySelectorAll('[data-chat-live="1"]').length;
      });

      ctx.transport.emit(
        makeEnvelope("chat.done", {
          sessionId: "sess-1",
          runId: "run-restored",
          status: "completed",
          error: null,
          usage: null,
          truncated: true,
        } satisfies ChatDone),
      );

      expect(ctx.reloadHistory).toHaveBeenCalledTimes(1);
      expect(liveCountDuringReload).toBe(0);
      expect(ctx.dom.threadEl.querySelectorAll('[data-chat-live="1"]')).toHaveLength(0);
      expect(ctx.dom.composerEl.textContent).toContain(t("ja", "chat.truncated"));
    });
  });

  describe("R7: 自分の発言のコピーボタンと平文 HTTP ガード", () => {
    it("自分の発言に data-action='copy' ボタンが付き、クリックで clipboard.writeText を呼んで「コピーしました」を出す", async () => {
      const writeText = vi.fn().mockResolvedValue(undefined);
      Object.defineProperty(navigator, "clipboard", {
        configurable: true,
        value: { writeText },
      });

      const ctx = setupChat({ plainHttp: false });
      activeController = ctx.controller;
      await flushMicrotasks();

      const inner = document.createElement("div");
      inner.className = "thread-inner";
      const wrap = document.createElement("div");
      wrap.className = "msg-user-wrap";
      const bubble = document.createElement("div");
      bubble.className = "msg-user";
      bubble.textContent = "コピーしたい発言";
      wrap.appendChild(bubble);
      inner.appendChild(wrap);
      ctx.dom.threadEl.appendChild(inner);
      await flushMicrotasks();

      const copyBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="copy"]')!;
      expect(copyBtn).toBeTruthy();
      expect(copyBtn.disabled).toBe(false);

      copyBtn.click();
      await flushMicrotasks();

      expect(writeText).toHaveBeenCalledWith("コピーしたい発言");
      expect(wrap.textContent).toContain(t("ja", "chat.copied"));
    });

    it("平文 HTTP では data-action='copy' ボタンが無効になり conn.httpWarning が title に付く", async () => {
      const writeText = vi.fn().mockResolvedValue(undefined);
      Object.defineProperty(navigator, "clipboard", {
        configurable: true,
        value: { writeText },
      });

      const ctx = setupChat({ plainHttp: true });
      activeController = ctx.controller;
      await flushMicrotasks();

      const inner = document.createElement("div");
      inner.className = "thread-inner";
      const wrap = document.createElement("div");
      wrap.className = "msg-user-wrap";
      const bubble = document.createElement("div");
      bubble.className = "msg-user";
      bubble.textContent = "平文HTTPの発言";
      wrap.appendChild(bubble);
      inner.appendChild(wrap);
      ctx.dom.threadEl.appendChild(inner);
      await flushMicrotasks();

      const copyBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="copy"]')!;
      expect(copyBtn).toBeTruthy();
      expect(copyBtn.disabled).toBe(true);
      expect(copyBtn.title).toBe(t("ja", "conn.httpWarning"));

      copyBtn.click();
      await flushMicrotasks();
      expect(writeText).not.toHaveBeenCalled();
    });
  });

  describe("AI の返答のコピーと会話の要約（chat.compact）", () => {
    function appendHistory(ctx: ReturnType<typeof setupChat>, msgs: HistMessage[]): HTMLElement {
      ctx.setHistory(msgs);
      const inner = document.createElement("div");
      inner.className = "thread-inner";
      for (const m of msgs) inner.appendChild(buildMessageElement(m, { msg: (k) => t("ja", k) }));
      ctx.dom.threadEl.replaceChildren(inner);
      return inner;
    }
    const reply = makeMessage(2, {
      parts: [
        { kind: "text", text: "調べます" },
        { kind: "tool", toolId: "t1", name: "bash", summary: "ls", state: "done" },
        { kind: "text", text: "終わりました" },
      ],
    });

    it("AI の返答の下にコピーボタンが付き、本文だけをコピーする（作業の行は含めない）", async () => {
      const writeText = vi.fn().mockResolvedValue(undefined);
      Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
      const ctx = setupChat();
      activeController = ctx.controller;
      await flushMicrotasks();
      const inner = appendHistory(ctx, [makeMessage(1, { role: "user", content: "やって" }), reply]);
      await flushMicrotasks();

      const card = inner.querySelector<HTMLElement>('.msg-ai[data-seq="2"]')!;
      const copyBtn = card.querySelector<HTMLButtonElement>(':scope > .msg-actions > button[data-action="copy"]')!;
      expect(copyBtn.title).toBe(t("ja", "chat.copy"));
      copyBtn.click();
      await flushMicrotasks();
      expect(writeText).toHaveBeenCalledWith("調べます\n\n終わりました");
      expect(card.querySelector(".msg-copy-feedback")?.textContent).toBe(t("ja", "chat.copied"));
    });

    it("本文の無い返答・要約・実行中のライブカードにはコピーボタンを付けず、平文 HTTP では無効にする", async () => {
      const ctx = setupChat({ plainHttp: true });
      activeController = ctx.controller;
      await flushMicrotasks();
      const toolOnly = makeMessage(3, { parts: [{ kind: "tool", toolId: "t", name: "bash", summary: "ls", state: "done" }] });
      const compact = makeMessage(4, {
        kind: "compact",
        content: "",
        parts: [{ kind: "compaction", reason: "manual", summary: "要約", tokensBefore: 10, tokensAfter: 2 }],
      });
      const inner = appendHistory(ctx, [reply, toolOnly, compact]);
      await flushMicrotasks();
      expect(inner.querySelector('[data-seq="3"] button[data-action="copy"]')).toBeNull();
      expect(inner.querySelector('[data-seq="4"] button[data-action="copy"]')).toBeNull();
      const btn = inner.querySelector<HTMLButtonElement>('[data-seq="2"] button[data-action="copy"]')!;
      expect(btn.disabled).toBe(true);
      expect(btn.title).toBe(t("ja", "conn.httpWarning"));
    });

    it("要約ボタンは AI の返答がまだ無い・シェルモード・切断中は押せず、title で理由を出す", async () => {
      const ctx = setupChat();
      activeController = ctx.controller;
      await flushMicrotasks();
      const btn = ctx.dom.compactBtn;
      expect(ctx.dom.compactLabelEl.textContent).toBe(t("ja", "chat.compact"));
      expect(btn.disabled).toBe(true);
      expect(btn.title).toBe(t("ja", "chat.compactNoConversation"));

      appendHistory(ctx, [reply]);
      await flushMicrotasks();
      expect(btn.disabled).toBe(false);
      expect(btn.title).toBe(t("ja", "chat.compactTitle"));

      ctx.dom.inputEl.value = "!ls";
      ctx.dom.inputEl.dispatchEvent(new Event("input"));
      expect(btn.disabled).toBe(true);
      ctx.dom.inputEl.value = "";
      ctx.dom.inputEl.dispatchEvent(new Event("input"));
      expect(btn.disabled).toBe(false);

      ctx.setConnected(false);
      ctx.setLangFlag("ja");
      expect(btn.disabled).toBe(true);
      expect(btn.title).toBe(t("ja", "chat.compactOffline"));
    });

    it("押すと選んでいるモデルで chat.compact を送り、要約中は停止ボタンになり、終わると履歴を取り直す", async () => {
      const ctx = setupChat();
      activeController = ctx.controller;
      await flushMicrotasks();
      appendHistory(ctx, [reply]);
      await flushMicrotasks();

      ctx.dom.compactBtn.click();
      await flushMicrotasks();
      expect(ctx.transport.request).toHaveBeenCalledWith("chat.compact", {
        sessionId: "sess-1",
        harness: "pi",
        model: "anthropic/claude-sonnet-4",
        effort: "medium",
        instructions: null,
      });
      const live = ctx.dom.threadEl.querySelector<HTMLElement>('[data-chat-live="1"]')!;
      expect(live.dataset.compact).toBe("1");
      expect(live.textContent).toContain(t("ja", "chat.compactRunning"));
      expect(ctx.dom.sendBtn.dataset.action).toBe("chat-abort");
      expect(ctx.dom.compactBtn.disabled).toBe(true);
      expect(ctx.dom.compactBtn.title).toBe(t("ja", "chat.compactBusy"));

      const chunk: ChatChunk = {
        sessionId: "sess-1",
        runId: "run-c",
        part: { kind: "compaction", reason: "manual", summary: "要約の本文", tokensBefore: 152000, tokensAfter: 31000 },
      };
      ctx.transport.emit(makeEnvelope("chat.chunk", chunk));
      expect(live.querySelector(".compaction-head")?.textContent).toContain("約 152k → 31k トークン");

      const done: ChatDone = { sessionId: "sess-1", runId: "run-c", status: "completed", error: null, usage: null, truncated: false };
      ctx.transport.emit(makeEnvelope("chat.done", done));
      expect(ctx.reloadHistory).toHaveBeenCalled();
      expect(ctx.dom.threadEl.querySelector('[data-chat-live="1"]')).toBeNull();
      expect(ctx.dom.sendBtn.dataset.action).toBe("send");
    });

    it("chat.compact が断られたらライブカードを消してエラーを出す", async () => {
      const ctx = setupChat();
      activeController = ctx.controller;
      await flushMicrotasks();
      appendHistory(ctx, [reply]);
      await flushMicrotasks();
      const err: ErrorBody = { code: "INVALID_PARAM", message: "このスレッドにはまだ要約する会話がありません", details: null };
      ctx.transport.request.mockImplementation((type: string) =>
        type === "chat.compact" ? Promise.reject(err) : Promise.resolve({ models: DEFAULT_MODELS.pi }),
      );
      ctx.dom.compactBtn.click();
      await flushMicrotasks();
      expect(ctx.dom.threadEl.querySelector('[data-chat-live="1"]')).toBeNull();
      const notice = ctx.dom.composerEl.querySelector('[data-role="chat-run-status"]')!;
      expect(notice.getAttribute("data-status")).toBe("failed");
      expect(ctx.dom.compactBtn.disabled).toBe(false);
    });
  });

  describe("モデルメニューと送信ボタンの仕上げ", () => {
    it("モデルの段は縦に送る入れ物に入り、ボタンにフォーカスがあるまま Esc で閉じる", async () => {
      const many: AiModel[] = Array.from({ length: 40 }, (_, i) => ({
        id: `provider/model-${i}`,
        name: `provider/model-${i}`,
        efforts: [],
        defaultEffort: null,
      }));
      const ctx = setupChat({ repoHarness: "pi", modelsByHarness: { pi: many } });
      activeController = ctx.controller;
      await flushMicrotasks();

      ctx.dom.effortBtn.focus();
      ctx.dom.effortBtn.click();
      expect(ctx.dom.effortMenu.hidden).toBe(false);
      const list = ctx.dom.effortMenu.querySelector<HTMLElement>(".effort-models");
      expect(list?.querySelectorAll("[data-model]").length).toBe(40);

      ctx.dom.effortBtn.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      expect(ctx.dom.effortMenu.hidden).toBe(true);
      expect(ctx.dom.effortBtn.getAttribute("aria-expanded")).toBe("false");
      expect(document.activeElement).toBe(ctx.dom.effortBtn);
    });

    it("モデルを選んでメニューを描き直しても、モデルの段のスクロール位置は先頭へ戻らない", async () => {
      const many: AiModel[] = Array.from({ length: 40 }, (_, i) => ({
        id: `provider/model-${i}`,
        name: `Model ${i}`,
        efforts: i === 30 ? ["low", "high"] : [],
        defaultEffort: i === 30 ? "high" : null,
      }));
      const ctx = setupChat({ repoHarness: "pi", modelsByHarness: { pi: many } });
      activeController = ctx.controller;
      await flushMicrotasks();

      ctx.dom.effortBtn.click();
      const before = ctx.dom.effortMenu.querySelector<HTMLElement>(".effort-models")!;
      before.scrollTop = 600;
      ctx.dom.effortMenu.querySelector<HTMLButtonElement>('[data-model="provider/model-30"]')!.click();

      expect(ctx.controller.getSelection()?.model).toBe("provider/model-30");
      const after = ctx.dom.effortMenu.querySelector<HTMLElement>(".effort-models")!;
      expect(after).not.toBe(before);
      expect(after.scrollTop).toBe(600);
    });

    it("Pi の off / minimal / xhigh も辞書の文言で出し、知らない段階はそのまま出す", async () => {
      const ctx = setupChat({
        repoHarness: "pi",
        modelsByHarness: {
          pi: [
            {
              id: "openai/gpt-x",
              name: "openai/gpt-x",
              efforts: ["off", "minimal", "low", "medium", "high", "xhigh", "ultra"],
              defaultEffort: "medium",
            },
          ],
        },
      });
      activeController = ctx.controller;
      await flushMicrotasks();

      // スライダーの点は aria-label で文言を持つ（見える文言は選んでいる段の上だけ）
      const labels = Array.from(
        ctx.dom.effortMenu.querySelectorAll<HTMLButtonElement>("[data-effort]"),
        (b) => b.getAttribute("aria-label"),
      );
      expect(labels).toEqual([
        t("ja", "chat.effortOff"),
        t("ja", "chat.effortMinimal"),
        t("ja", "chat.effortLow"),
        t("ja", "chat.effortMedium"),
        t("ja", "chat.effortHigh"),
        t("ja", "chat.effortXhigh"),
        "ultra",
      ]);
    });

    it("シェルモードでも、ワークツリーを選んでいないときと切断中は送信ボタンを押せない", async () => {
      const ctx = setupChat({ sessionId: null });
      activeController = ctx.controller;
      await flushMicrotasks();

      ctx.dom.inputEl.value = "!ls";
      ctx.dom.inputEl.dispatchEvent(new Event("input", { bubbles: true }));
      expect(ctx.dom.sendBtn.disabled).toBe(true);

      ctx.setSessionFlag("sess-1", "pi");
      await flushMicrotasks();
      ctx.dom.inputEl.dispatchEvent(new Event("input", { bubbles: true }));
      expect(ctx.dom.sendBtn.disabled).toBe(false);

      ctx.setConnected(false);
      ctx.controller.setLang("ja");
      expect(ctx.dom.sendBtn.disabled).toBe(true);
    });
  });
});

describe("画像の添付", () => {
  let activeController: ChatUiController | null = null;

  beforeEach(() => {
    localStorage.clear();
    sessionStorage.clear();
    document.body.innerHTML = "";
  });

  afterEach(() => {
    activeController?.destroy();
    activeController = null;
    vi.restoreAllMocks();
  });

  const PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3]);

  function pasteFiles(target: HTMLElement, files: File[]): Event {
    const ev = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(ev, "clipboardData", {
      value: {
        items: files.map((f) => ({ kind: "file", type: f.type, getAsFile: () => f })),
        files,
      },
    });
    target.dispatchEvent(ev);
    return ev;
  }

  async function waitFor(cond: () => boolean): Promise<void> {
    for (let i = 0; i < 50 && !cond(); i += 1) {
      await new Promise((r) => setTimeout(r, 5));
    }
    expect(cond()).toBe(true);
  }

  it("貼り付けた画像を縮小表示し、本文が空でも chat.send の images に入れて送る", async () => {
    const ctx = setupChat();
    activeController = ctx.controller;
    await flushMicrotasks();

    const ev = pasteFiles(ctx.dom.inputEl, [new File([PNG], "shot.png", { type: "image/png" })]);
    expect(ev.defaultPrevented).toBe(true);
    const tray = ctx.dom.composerEl.querySelector<HTMLElement>('[data-role="chat-attachments"]')!;
    await waitFor(() => tray.querySelectorAll("img").length === 1);
    expect(tray.hidden).toBe(false);
    expect(tray.querySelector("img")!.getAttribute("src")).toMatch(/^data:image\/png;base64,/);
    expect(ctx.dom.sendBtn.disabled).toBe(false);

    expect(ctx.controller.submit("")).toBe(true);
    await flushMicrotasks();
    const [, payload] = ctx.transport.request.mock.calls.find(([type]) => type === "chat.send")!;
    const images = (payload as { images: { mimeType: string; data: string }[] }).images;
    expect(images).toHaveLength(1);
    expect(images[0]!.mimeType).toBe("image/png");
    expect(atob(images[0]!.data).charCodeAt(0)).toBe(0x89);
    // 送ったら置き場は空になり、吹き出しに画像の札が出る
    expect(tray.hidden).toBe(true);
    const chip = ctx.dom.threadEl.querySelector(".msg-user-image");
    expect(chip?.textContent).toBe(t("ja", "chat.imageLabel").replace("{n}", "1"));
  });

  it("対応しない形式は足さずに案内を出し、× で外せる", async () => {
    const ctx = setupChat();
    activeController = ctx.controller;
    await flushMicrotasks();

    pasteFiles(ctx.dom.inputEl, [
      new File(["<svg/>"], "a.svg", { type: "image/svg+xml" }),
      new File([PNG], "b.png", { type: "image/png" }),
    ]);
    const tray = ctx.dom.composerEl.querySelector<HTMLElement>('[data-role="chat-attachments"]')!;
    await waitFor(() => tray.querySelectorAll("img").length === 1);
    expect(ctx.dom.composerEl.querySelector('[data-role="chat-attach-error"]')?.textContent).toBe(
      t("ja", "chat.imageUnsupported"),
    );
    tray.querySelector<HTMLButtonElement>(".attach-remove")!.click();
    expect(tray.hidden).toBe(true);
    expect(ctx.dom.sendBtn.disabled).toBe(true);
  });

  it("文字だけの貼り付けは邪魔しない", async () => {
    const ctx = setupChat();
    activeController = ctx.controller;
    await flushMicrotasks();
    const ev = pasteFiles(ctx.dom.inputEl, []);
    expect(ev.defaultPrevented).toBe(false);
  });
});

describe("自分の発言の画像の行", () => {
  it("履歴の本文の後ろの画像の行を札にし、元の本文は data-content に残す", () => {
    const content = "見て\n\n[Attached image: /d/attachments/S/1.png]\n[Attached image: /d/attachments/S/2.png]";
    const el = buildMessageElement(makeMessage(3, { role: "user", content }), {
      msg: (k) => t("ja", k),
      onOpenFile: () => {},
    } as Parameters<typeof buildMessageElement>[1]);
    expect(el.querySelector(".msg-user-text")?.textContent).toBe("見て");
    const chips = Array.from(el.querySelectorAll<HTMLElement>(".msg-user-image"));
    expect(chips.map((c) => c.title)).toEqual(["/d/attachments/S/1.png", "/d/attachments/S/2.png"]);
    expect(el.dataset.content).toBe(content);
  });

  it("画像の行が無ければそのまま出す", () => {
    const el = buildMessageElement(makeMessage(3, { role: "user", content: "[Attached image: x" }), {
      msg: (k) => t("ja", k),
      onOpenFile: () => {},
    } as Parameters<typeof buildMessageElement>[1]);
    expect(el.querySelector(".msg-user")?.textContent).toBe("[Attached image: x");
    expect(el.dataset.content).toBeUndefined();
  });
});
