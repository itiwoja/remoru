import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import html from "../index.html?raw";
import { TOKEN_STORAGE_KEY, UI_STORAGE_KEY } from "../src/conn";
import { t } from "../src/i18n";
import type { Envelope, HistLoadResponse, HistMessage } from "../src/protocol.gen";

class BootstrapFakeWebSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 3;
  static instances: BootstrapFakeWebSocket[] = [];

  readonly url: string;
  readyState = BootstrapFakeWebSocket.CONNECTING;
  sent: string[] = [];
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: unknown) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;

  constructor(url: string) {
    this.url = url;
    BootstrapFakeWebSocket.instances.push(this);
  }

  send(data: string): void {
    this.sent.push(data);
  }

  close(): void {
    if (this.readyState === BootstrapFakeWebSocket.CLOSED) return;
    this.readyState = BootstrapFakeWebSocket.CLOSED;
    this.onclose?.({});
  }

  emitOpen(): void {
    this.readyState = BootstrapFakeWebSocket.OPEN;
    this.onopen?.({});
  }

  emitEnvelope(env: Envelope): void {
    this.onmessage?.({ data: JSON.stringify(env) });
  }

  sentEnvelopes(): Envelope[] {
    return this.sent.map((raw) => JSON.parse(raw) as Envelope);
  }
}

function mountIndexBody(): void {
  const body = html
    .replace(/^[\s\S]*<body>/, "")
    .replace(/<\/body>[\s\S]*$/, "")
    .replace(/<script[\s\S]*?<\/script>/g, "");
  document.body.innerHTML = body;
}

describe("M2 の起動結線", () => {
  const originalWebSocket = globalThis.WebSocket;
  const cleanups: Array<() => void> = [];

  beforeEach(() => {
    vi.resetModules();
    BootstrapFakeWebSocket.instances = [];
    localStorage.clear();
    sessionStorage.clear();
  });

  afterEach(() => {
    while (cleanups.length > 0) {
      cleanups.pop()?.();
    }
    vi.clearAllTimers();
    vi.useRealTimers();
    globalThis.WebSocket = originalWebSocket;
    localStorage.clear();
    sessionStorage.clear();
  });

  it("3ペイン UI と接続画面が同じページに同居する", async () => {
    mountIndexBody();

    const mod = await import("../src/main");
    cleanups.push(() => {
      mod.historyView?.dispose();
      mod.connectView.dispose();
      mod.ui.destroy();
    });

    // #9 の 3ペイン枠
    for (const id of [
      "railChat", "sidebar", "projects", "thread",
      "composer", "input", "send", "settings", "conn",
    ]) {
      expect(document.getElementById(id), id).not.toBeNull();
    }
    // #7 の接続画面・切断バナー
    expect(document.querySelector(".conn-shell")).not.toBeNull();
    expect(document.querySelector('[data-role="disconnect-banner"]')).not.toBeNull();
    expect(document.querySelector('[data-role="http-warning"]')).not.toBeNull();
    expect(document.documentElement.lang).toMatch(/^(ja|en)$/);
  });

  it("起動コード経由でセッション選択すると hist.load を送信し応答が画面に出る（選択解除でクリアされ二重描画しない）", async () => {
    mountIndexBody();
    localStorage.setItem(TOKEN_STORAGE_KEY, "tok-bootstrap");
    globalThis.WebSocket = BootstrapFakeWebSocket as unknown as typeof WebSocket;

    const mod = await import("../src/main");
    cleanups.push(() => {
      mod.historyView?.dispose();
      mod.connectView.dispose();
      mod.ui.destroy();
    });

    expect(mod.historyView).not.toBeNull();
    // 接続UIは body の横並びに追加せず、メイン欄内でスレッドの上に置く。
    expect(document.querySelector("#main > #connectOutlet > .conn-shell")).not.toBeNull();
    expect(document.querySelector("body > .conn-shell")).toBeNull();
    expect(BootstrapFakeWebSocket.instances).toHaveLength(1);
    const ws = BootstrapFakeWebSocket.instances[0];
    ws.emitOpen();
    ws.emitEnvelope({
      v: 1,
      id: "h-welcome",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 10,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    mod.ui.setRepos(
      [
        {
          repoId: "repo-1",
          name: "remoru",
          defaultBranch: "main",
          harness: "pi",
          status: "ready",
        },
      ],
      {
        "repo-1": [
          {
            branch: "main",
            isMain: true,
            sessionId: "sess-boot-1",
          },
          {
            branch: "empty-wt",
            isMain: false,
            sessionId: null,
          },
        ],
      },
    );

    const threadEl = document.getElementById("thread")!;
    const wtBtn = document.querySelector<HTMLButtonElement>(
      '.worktree[data-repo="repo-1"][data-branch="main"]',
    );
    expect(wtBtn).not.toBeNull();
    wtBtn!.click();

    // ui.ts の renderEmptyThread() で上書きされず、historyView の読み込み中が出ていること
    expect(threadEl.querySelector('[data-role="hist-loading"]')).not.toBeNull();

    // hist.load が送信されていること
    const loadReqs = ws.sentEnvelopes().filter((e) => e.type === "hist.load");
    expect(loadReqs).toHaveLength(1);
    expect(loadReqs[0].data).toEqual({ sessionId: "sess-boot-1" });

    // hist.load 応答を返すと画面に出ること
    const messages: HistMessage[] = [
      {
        seq: 2,
        role: "assistant",
        kind: "chat",
        content: "",
        harness: "pi",
        model: "gpt-5",
        effort: null,
        status: "complete",
        exitCode: null,
        outputBytes: null,
        outputTruncated: null,
        createdAt: "2026-01-01T00:00:02Z",
        parts: [{ kind: "text", text: "起動結線からの応答" }],
      },
      {
        seq: 1,
        role: "user",
        kind: "chat",
        content: "起動結線の質問",
        harness: "pi",
        model: "gpt-5",
        effort: null,
        status: "complete",
        exitCode: null,
        outputBytes: null,
        outputTruncated: null,
        createdAt: "2026-01-01T00:00:01Z",
        parts: null,
      },
    ];
    ws.emitEnvelope({
      v: 1,
      id: "h-load-1",
      type: "hist.load",
      ref: loadReqs[0].id,
      seq: null,
      data: {
        messages,
        oldestSeq: 1,
        hasMore: true,
      } satisfies HistLoadResponse,
      error: null,
    });

    expect(threadEl.textContent).toContain("起動結線の質問");
    expect(threadEl.textContent).toContain("起動結線からの応答");
    expect(threadEl.querySelector('[data-role="hist-load-more"]')).not.toBeNull();

    // ui.ts の設定変更（applyI18n）が走っても #thread が上書きされないこと
    mod.ui.setSettings({ fontSize: "large" });
    expect(threadEl.textContent).toContain("起動結線の質問");
    expect(threadEl.textContent).toContain("起動結線からの応答");

    // sessionId が null のワークツリー選択（選択解除）で clear() が呼ばれること
    const emptyWtBtn = document.querySelector<HTMLButtonElement>(
      '.worktree[data-repo="repo-1"][data-branch="empty-wt"]',
    );
    expect(emptyWtBtn).not.toBeNull();
    emptyWtBtn!.click();

    expect(mod.historyView!.getMessages()).toEqual([]);
    expect(threadEl.querySelector(".empty h1")?.textContent).toBe(t("ja", "chat.empty"));
  });

  it("設定で言語を変えた直後に履歴（空表示・追加取得・再取得）・接続画面・接続バナーへ即反映され remoru.ui.lang に一本化される", async () => {
    vi.useFakeTimers();
    mountIndexBody();
    localStorage.setItem(TOKEN_STORAGE_KEY, "tok-lang-live");
    globalThis.WebSocket = BootstrapFakeWebSocket as unknown as typeof WebSocket;

    const mod = await import("../src/main");
    cleanups.push(() => {
      mod.historyView?.dispose();
      mod.connectView.dispose();
      mod.ui.destroy();
    });

    const ws1 = BootstrapFakeWebSocket.instances[0];
    ws1.emitOpen();
    ws1.emitEnvelope({
      v: 1,
      id: "h-welcome-1",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 10,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    const threadEl = document.getElementById("thread")!;
    // 初期状態は日本語
    expect(threadEl.querySelector(".empty h1")?.textContent).toBe(t("ja", "chat.empty"));
    expect(document.querySelector('[data-role="connect-title"]')?.textContent).toBe(
      t("ja", "conn.title"),
    );

    // 設定モーダルで英語へ切替
    mod.ui.openSettingsModal();
    document.querySelector<HTMLButtonElement>('#langSwitch button[data-lang="en"]')!.click();

    // 保存キーが remoru.ui.lang に一本化されていること
    const saved = JSON.parse(localStorage.getItem(UI_STORAGE_KEY) ?? "{}") as Record<
      string,
      unknown
    >;
    expect(saved.lang).toBe("en");
    expect(saved.language).toBeUndefined();

    // 直後に履歴の空表示・接続画面の文言が英語になること
    expect(document.documentElement.lang).toBe("en");
    expect(threadEl.querySelector(".empty h1")?.textContent).toBe(t("en", "chat.empty"));
    expect(document.querySelector('[data-role="connect-title"]')?.textContent).toBe(
      t("en", "conn.title"),
    );
    expect(document.querySelector('[data-role="connect-submit"]')?.textContent).toBe(
      t("en", "conn.connect"),
    );

    // セッション選択 → 追加取得ボタンが英語で表示されること
    mod.ui.setRepos(
      [
        {
          repoId: "repo-1",
          name: "remoru",
          defaultBranch: "main",
          harness: "pi",
          status: "ready",
        },
      ],
      {
        "repo-1": [{ branch: "main", isMain: true, sessionId: "sess-lang-1" }],
      },
    );
    document
      .querySelector<HTMLButtonElement>('.worktree[data-repo="repo-1"][data-branch="main"]')!
      .click();

    const loadReq = ws1.sentEnvelopes().find((e) => e.type === "hist.load")!;
    const msg1: HistMessage = {
      seq: 5,
      role: "user",
      kind: "chat",
      content: "hello",
      harness: "pi",
      model: "gpt-5",
      effort: null,
      status: "complete",
      exitCode: null,
      outputBytes: null,
      outputTruncated: null,
      createdAt: "2026-01-01T00:00:01Z",
      parts: null,
    };
    ws1.emitEnvelope({
      v: 1,
      id: "h-load-1",
      type: "hist.load",
      ref: loadReq.id,
      seq: null,
      data: {
        messages: [msg1],
        oldestSeq: 5,
        hasMore: true,
      } satisfies HistLoadResponse,
      error: null,
    });

    expect(threadEl.querySelector('[data-role="hist-load-more"]')?.textContent).toBe(
      t("en", "hist.loadMore"),
    );

    // 切断すると接続バナーが英語で表示されること
    ws1.close();
    const bannerText = document.querySelector('[data-role="banner-text"]')!;
    expect(bannerText.textContent).toBe(t("en", "conn.disconnected"));

    // 再接続後の再取得表示が履歴ビュー・接続通知とも英語になること
    vi.advanceTimersByTime(1000);
    expect(BootstrapFakeWebSocket.instances).toHaveLength(2);
    const ws2 = BootstrapFakeWebSocket.instances[1];
    ws2.emitOpen();
    ws2.emitEnvelope({
      v: 1,
      id: "h-welcome-2",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 12,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    expect(threadEl.querySelector('[data-role="hist-reloading"]')?.textContent).toBe(
      t("en", "hist.reloading"),
    );
    expect(document.querySelector('[data-role="reloading-notice"]')?.textContent).toBe(
      t("en", "conn.reloading"),
    );

    // 再取得中に日本語へ戻すと即座に日本語へ切り替わること
    document.querySelector<HTMLButtonElement>('#langSwitch button[data-lang="ja"]')!.click();
    expect(threadEl.querySelector('[data-role="hist-reloading"]')?.textContent).toBe(
      t("ja", "hist.reloading"),
    );
    expect(document.querySelector('[data-role="reloading-notice"]')?.textContent).toBe(
      t("ja", "conn.reloading"),
    );
    expect(threadEl.querySelector('[data-role="hist-load-more"]')?.textContent).toBe(
      t("ja", "hist.loadMore"),
    );
  });

  it("設定で英語を保存して再起動した後も、接続画面・接続バナー・履歴の空表示・追加取得・再取得表示がすべて英語に揃う", async () => {
    vi.useFakeTimers();
    mountIndexBody();
    globalThis.WebSocket = BootstrapFakeWebSocket as unknown as typeof WebSocket;

    // 1回目の起動で設定モーダルから英語を保存
    const first = await import("../src/main");
    first.ui.openSettingsModal();
    document.querySelector<HTMLButtonElement>('#langSwitch button[data-lang="en"]')!.click();
    first.historyView?.dispose();
    first.connectView.dispose();
    first.ui.destroy();

    // 保存済み設定を残したまま再起動を再現
    vi.resetModules();
    BootstrapFakeWebSocket.instances = [];
    localStorage.setItem(TOKEN_STORAGE_KEY, "tok-lang-reboot");
    mountIndexBody();

    const second = await import("../src/main");
    cleanups.push(() => {
      second.historyView?.dispose();
      second.connectView.dispose();
      second.ui.destroy();
    });

    const threadEl = document.getElementById("thread")!;
    // 再起動直後の空表示と接続画面が英語
    expect(document.documentElement.lang).toBe("en");
    expect(threadEl.querySelector(".empty h1")?.textContent).toBe(t("en", "chat.empty"));
    expect(document.querySelector('[data-role="connect-title"]')?.textContent).toBe(
      t("en", "conn.title"),
    );
    expect(document.querySelector('[data-role="connect-submit"]')?.textContent).toBe(
      t("en", "conn.connect"),
    );
    expect(document.getElementById("settingsTitle")?.textContent).toBe(t("en", "settings.title"));

    // 接続確立 → セッション選択 → 追加取得ボタンが英語
    const ws1 = BootstrapFakeWebSocket.instances[0];
    ws1.emitOpen();
    ws1.emitEnvelope({
      v: 1,
      id: "h-reboot-w1",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 20,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    second.ui.setRepos(
      [
        {
          repoId: "repo-1",
          name: "remoru",
          defaultBranch: "main",
          harness: "pi",
          status: "ready",
        },
      ],
      {
        "repo-1": [{ branch: "main", isMain: true, sessionId: "sess-reboot-1" }],
      },
    );
    document
      .querySelector<HTMLButtonElement>('.worktree[data-repo="repo-1"][data-branch="main"]')!
      .click();

    const loadReq = ws1.sentEnvelopes().find((e) => e.type === "hist.load")!;
    ws1.emitEnvelope({
      v: 1,
      id: "h-reboot-load",
      type: "hist.load",
      ref: loadReq.id,
      seq: null,
      data: {
        messages: [
          {
            seq: 10,
            role: "user",
            kind: "chat",
            content: "reboot msg",
            harness: "pi",
            model: "gpt-5",
            effort: null,
            status: "complete",
            exitCode: null,
            outputBytes: null,
            outputTruncated: null,
            createdAt: "2026-01-01T00:00:01Z",
            parts: null,
          },
        ],
        oldestSeq: 10,
        hasMore: true,
      } satisfies HistLoadResponse,
      error: null,
    });

    expect(threadEl.querySelector('[data-role="hist-load-more"]')?.textContent).toBe(
      t("en", "hist.loadMore"),
    );

    // 切断 → 接続バナーが英語、再接続 → 再取得表示が英語
    ws1.close();
    expect(document.querySelector('[data-role="banner-text"]')?.textContent).toBe(
      t("en", "conn.disconnected"),
    );

    vi.advanceTimersByTime(1000);
    const ws2 = BootstrapFakeWebSocket.instances[1];
    ws2.emitOpen();
    ws2.emitEnvelope({
      v: 1,
      id: "h-reboot-w2",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 22,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    expect(threadEl.querySelector('[data-role="hist-reloading"]')?.textContent).toBe(
      t("en", "hist.reloading"),
    );
    expect(document.querySelector('[data-role="reloading-notice"]')?.textContent).toBe(
      t("en", "conn.reloading"),
    );
  });

  it("接続画面の言語切替でも remoru.ui.lang に保存して UI と同期し、旧キー remoru.ui.language も後方互換で読める", async () => {
    mountIndexBody();
    // 旧キー remoru.ui.language が残っていた場合の後方互換
    localStorage.setItem(UI_STORAGE_KEY, JSON.stringify({ language: "en" }));

    const first = await import("../src/main");
    expect(document.documentElement.lang).toBe("en");
    expect(document.querySelector('[data-role="connect-title"]')?.textContent).toBe(
      t("en", "conn.title"),
    );
    expect(document.getElementById("thread")?.querySelector(".empty h1")?.textContent).toBe(
      t("en", "chat.empty"),
    );
    expect(document.getElementById("settingsTitle")?.textContent).toBe(t("en", "settings.title"));

    // 接続画面の言語ボタンで日本語へ切替 -> remoru.ui.lang に保存され UI も同期する
    document.querySelector<HTMLButtonElement>('.connect-lang-btn[data-lang="ja"]')!.click();
    const saved = JSON.parse(localStorage.getItem(UI_STORAGE_KEY) ?? "{}") as Record<
      string,
      unknown
    >;
    expect(saved.lang).toBe("ja");
    expect(saved.language).toBeUndefined();
    expect(document.getElementById("settingsTitle")?.textContent).toBe(t("ja", "settings.title"));
    expect(document.getElementById("thread")?.querySelector(".empty h1")?.textContent).toBe(
      t("ja", "chat.empty"),
    );

    first.historyView?.dispose();
    first.connectView.dispose();
    first.ui.destroy();
  });

  it("10. main.ts がアダプタを initUi に注入して起動し、接続状態・リポジトリ操作・トークン削除が WebSocket と連動する", async () => {
    mountIndexBody();
    localStorage.setItem(TOKEN_STORAGE_KEY, "tok-adapter");
    globalThis.WebSocket = BootstrapFakeWebSocket as unknown as typeof WebSocket;

    const mod = await import("../src/main");
    cleanups.push(() => {
      mod.bridge.dispose();
      mod.uiClient.dispose();
      mod.shellUi.destroy();
      mod.historyView?.dispose();
      mod.connectView.dispose();
      mod.ui.destroy();
    });

    const ws = BootstrapFakeWebSocket.instances[0];
    ws.emitOpen();
    ws.emitEnvelope({
      v: 1,
      id: "h-w-adapter",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 1,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    // conn.welcome でサイドバーの接続状態がオンラインになる
    const connEl = document.getElementById("conn")!;
    expect(connEl.classList.contains("off")).toBe(false);

    // repo.changed ★ がサイドバーに反映され、トグル展開で tree.list が送られる
    ws.emitEnvelope({
      v: 1,
      id: "h-rc-1",
      type: "repo.changed",
      ref: null,
      seq: 2,
      data: {
        repos: [
          {
            repoId: "repo-1",
            name: "remoru",
            defaultBranch: "main",
            harness: "pi",
            status: "ready",
          },
        ],
      },
      error: null,
    });

    const toggleBtn = document.querySelector<HTMLButtonElement>('[data-toggle="repo-1"]');
    expect(toggleBtn).not.toBeNull();
    toggleBtn!.click();

    const treeListReq = ws.sentEnvelopes().find((e) => e.type === "tree.list");
    expect(treeListReq).toBeDefined();
    expect(treeListReq?.data).toEqual({ repoId: "repo-1" });

    ws.emitEnvelope({
      v: 1,
      id: "h-tl-1",
      type: "tree.list",
      ref: treeListReq!.id,
      seq: null,
      data: {
        worktrees: [{ branch: "main", isMain: false, sessionId: "sess-from-tree" }],
      },
      error: null,
    });
    await Promise.resolve();
    await Promise.resolve();
    expect(
      document.querySelector('.worktree[data-repo="repo-1"][data-branch="main"]'),
    ).not.toBeNull();

    // 設定モーダルの「このブラウザからトークンを消す」でトークン削除＋切断される
    mod.ui.openSettingsModal();
    document.getElementById("forgetTokenBtn")!.click();
    expect(localStorage.getItem(TOKEN_STORAGE_KEY)).toBeNull();
    expect(ws.readyState).toBe(BootstrapFakeWebSocket.CLOSED);
    expect(connEl.classList.contains("off")).toBe(true);
  });

  it("12. 起動コード経由でワークツリー選択すると historyView.load と shellUi.setSession が両方呼ばれ ! 入力が shell.exec になる", async () => {
    mountIndexBody();
    localStorage.setItem(TOKEN_STORAGE_KEY, "tok-shell-wire");
    globalThis.WebSocket = BootstrapFakeWebSocket as unknown as typeof WebSocket;

    const mod = await import("../src/main");
    cleanups.push(() => {
      mod.bridge.dispose();
      mod.uiClient.dispose();
      mod.shellUi.destroy();
      mod.historyView?.dispose();
      mod.connectView.dispose();
      mod.ui.destroy();
    });

    const ws = BootstrapFakeWebSocket.instances[0];
    ws.emitOpen();
    ws.emitEnvelope({
      v: 1,
      id: "h-w-shell",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 1,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    mod.ui.setRepos(
      [
        {
          repoId: "repo-1",
          name: "remoru",
          defaultBranch: "main",
          harness: "pi",
          status: "ready",
        },
      ],
      {
        "repo-1": [{ branch: "feat/shell", isMain: false, sessionId: "sess-shell-12" }],
      },
    );

    // 本番と同じくサイドバーのワークツリーボタンをクリックして選択する（setSession 直接呼び出しはしない）
    const wtBtn = document.querySelector<HTMLButtonElement>(
      '.worktree[data-repo="repo-1"][data-branch="feat/shell"]',
    );
    expect(wtBtn).not.toBeNull();
    wtBtn!.click();

    // historyView.load が走って hist.load が送られていること
    const histReq = ws.sentEnvelopes().find((e) => e.type === "hist.load");
    expect(histReq?.data).toEqual({ sessionId: "sess-shell-12" });

    // hist.load 応答を返す
    ws.emitEnvelope({
      v: 1,
      id: "h-hl-12",
      type: "hist.load",
      ref: histReq!.id,
      seq: null,
      data: {
        messages: [],
        oldestSeq: null,
        hasMore: false,
      } satisfies HistLoadResponse,
      error: null,
    });

    // ! コマンドを入力して Enter 送信すると shell.exec が送られること
    const input = document.getElementById("input") as HTMLTextAreaElement;
    input.value = "!echo wired";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    expect(mod.shellUi.isShellMode()).toBe(true);
    expect(document.getElementById("shellWhere")?.textContent).toContain("remoru/feat/shell");

    input.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }),
    );

    const shellExecReq = ws.sentEnvelopes().find((e) => e.type === "shell.exec");
    expect(shellExecReq).toBeDefined();
    expect(shellExecReq?.data).toEqual({
      sessionId: "sess-shell-12",
      command: "echo wired",
    });
  });

  it("11b. 起動コード経由でシェル実行完了後に再接続リロード(hist.load)が届いても .msg-shell が重複しない", async () => {
    vi.useFakeTimers();
    mountIndexBody();
    localStorage.setItem(TOKEN_STORAGE_KEY, "tok-dedup");
    globalThis.WebSocket = BootstrapFakeWebSocket as unknown as typeof WebSocket;

    const mod = await import("../src/main");
    cleanups.push(() => {
      mod.bridge.dispose();
      mod.uiClient.dispose();
      mod.shellUi.destroy();
      mod.historyView?.dispose();
      mod.connectView.dispose();
      mod.ui.destroy();
    });

    const ws1 = BootstrapFakeWebSocket.instances[0];
    ws1.emitOpen();
    ws1.emitEnvelope({
      v: 1,
      id: "h-w-dedup-1",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 1,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    mod.ui.setRepos(
      [
        {
          repoId: "repo-1",
          name: "remoru",
          defaultBranch: "main",
          harness: "pi",
          status: "ready",
        },
      ],
      {
        "repo-1": [{ branch: "main", isMain: false, sessionId: "sess-dedup" }],
      },
    );
    document
      .querySelector<HTMLButtonElement>('.worktree[data-repo="repo-1"][data-branch="main"]')!
      .click();

    const firstHist = ws1.sentEnvelopes().find((e) => e.type === "hist.load")!;
    ws1.emitEnvelope({
      v: 1,
      id: "h-hl-dedup-1",
      type: "hist.load",
      ref: firstHist.id,
      seq: null,
      data: {
        messages: [
          {
            seq: 1,
            role: "user",
            kind: "chat",
            content: "既存の会話",
            harness: null,
            model: null,
            effort: null,
            status: "complete",
            exitCode: null,
            outputBytes: null,
            outputTruncated: null,
            createdAt: "2026-01-01T00:00:00Z",
            parts: null,
          },
        ],
        oldestSeq: 1,
        hasMore: false,
      } satisfies HistLoadResponse,
      error: null,
    });

    // !ls を実行して完了させる
    const input = document.getElementById("input") as HTMLTextAreaElement;
    input.value = "!ls";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }),
    );
    const execReq = ws1.sentEnvelopes().find((e) => e.type === "shell.exec")!;
    ws1.emitEnvelope({
      v: 1,
      id: "h-exec-1",
      type: "shell.exec",
      ref: execReq.id,
      seq: null,
      data: { runId: "run-dedup-1" },
      error: null,
    });
    ws1.emitEnvelope({
      v: 1,
      id: "h-exit-1",
      type: "shell.exit",
      ref: null,
      seq: 2,
      data: {
        sessionId: "sess-dedup",
        runId: "run-dedup-1",
        status: "exited",
        exitCode: 0,
        truncated: false,
      },
      error: null,
    });

    const threadEl = document.getElementById("thread")!;
    expect(threadEl.querySelectorAll(".msg-shell")).toHaveLength(1);

    // 切断 → 再接続で .loader を挟まない hist.load リロードが返る
    ws1.close();
    vi.advanceTimersByTime(1000);
    const ws2 = BootstrapFakeWebSocket.instances[1];
    ws2.emitOpen();
    ws2.emitEnvelope({
      v: 1,
      id: "h-w-dedup-2",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 2,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    const reloadReq = ws2.sentEnvelopes().find((e) => e.type === "hist.load")!;
    ws2.emitEnvelope({
      v: 1,
      id: "h-hl-dedup-2",
      type: "hist.load",
      ref: reloadReq.id,
      seq: null,
      data: {
        messages: [
          {
            seq: 2,
            role: "user",
            kind: "shell",
            content: "ls",
            harness: null,
            model: null,
            effort: null,
            status: "complete",
            exitCode: 0,
            outputBytes: 10,
            outputTruncated: false,
            createdAt: "2026-01-01T00:00:01Z",
            parts: null,
          },
          {
            seq: 1,
            role: "user",
            kind: "chat",
            content: "既存の会話",
            harness: null,
            model: null,
            effort: null,
            status: "complete",
            exitCode: null,
            outputBytes: null,
            outputTruncated: null,
            createdAt: "2026-01-01T00:00:00Z",
            parts: null,
          },
        ],
        oldestSeq: 1,
        hasMore: false,
      } satisfies HistLoadResponse,
      error: null,
    });

    await Promise.resolve();
    await Promise.resolve();

    expect(threadEl.querySelectorAll(".msg-shell")).toHaveLength(1);
  });

  it("14. bridge.ts 統合後も remoru.ui.lang の言語設定が接続画面・履歴ビュー・シェル UI に反映される", async () => {
    mountIndexBody();
    localStorage.setItem(TOKEN_STORAGE_KEY, "tok-lang-shell");
    globalThis.WebSocket = BootstrapFakeWebSocket as unknown as typeof WebSocket;

    const mod = await import("../src/main");
    cleanups.push(() => {
      mod.bridge.dispose();
      mod.uiClient.dispose();
      mod.shellUi.destroy();
      mod.historyView?.dispose();
      mod.connectView.dispose();
      mod.ui.destroy();
    });

    const ws = BootstrapFakeWebSocket.instances[0];
    ws.emitOpen();
    ws.emitEnvelope({
      v: 1,
      id: "h-w-lang-14",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 1,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    mod.ui.setRepos(
      [
        {
          repoId: "repo-1",
          name: "remoru",
          defaultBranch: "main",
          harness: "pi",
          status: "ready",
        },
      ],
      {
        "repo-1": [{ branch: "main", isMain: false, sessionId: "sess-lang-14" }],
      },
    );
    document
      .querySelector<HTMLButtonElement>('.worktree[data-repo="repo-1"][data-branch="main"]')!
      .click();
    const loadReq = ws.sentEnvelopes().find((e) => e.type === "hist.load")!;
    ws.emitEnvelope({
      v: 1,
      id: "h-hl-lang-14",
      type: "hist.load",
      ref: loadReq.id,
      seq: null,
      data: {
        messages: [],
        oldestSeq: null,
        hasMore: false,
      } satisfies HistLoadResponse,
      error: null,
    });

    // シェルモードに入り、設定から英語へ切替える
    const input = document.getElementById("input") as HTMLTextAreaElement;
    input.value = "!pwd";
    input.dispatchEvent(new Event("input", { bubbles: true }));

    mod.ui.openSettingsModal();
    document.querySelector<HTMLButtonElement>('#langSwitch button[data-lang="en"]')!.click();
    await Promise.resolve();

    const saved = JSON.parse(localStorage.getItem(UI_STORAGE_KEY) ?? "{}") as Record<
      string,
      unknown
    >;
    expect(saved.lang).toBe("en");
    expect(saved.language).toBeUndefined();
    expect(document.querySelector('[data-role="connect-title"]')?.textContent).toBe(
      t("en", "conn.title"),
    );
    expect(document.getElementById("thread")?.querySelector(".empty h1")?.textContent).toBe(
      t("en", "chat.empty"),
    );
    expect(document.getElementById("shellBadgeLabel")?.textContent).toBe(t("en", "shell.mode"));
    expect(document.getElementById("shellWhere")?.textContent).toBe(
      t("en", "chat.shellWhere").replace("{path}", "remoru/main"),
    );
  });

  it("15. (指摘1) 起動コード経由で実行中シェルがある再接続後に言語変更と追加取得(hist.more)を挟んでも .msg-shell が重複しない", async () => {
    vi.useFakeTimers();
    mountIndexBody();
    localStorage.setItem(TOKEN_STORAGE_KEY, "tok-dedup-running");
    globalThis.WebSocket = BootstrapFakeWebSocket as unknown as typeof WebSocket;

    const mod = await import("../src/main");
    cleanups.push(() => {
      mod.bridge.dispose();
      mod.uiClient.dispose();
      mod.shellUi.destroy();
      mod.historyView?.dispose();
      mod.connectView.dispose();
      mod.ui.destroy();
    });

    const ws1 = BootstrapFakeWebSocket.instances[0];
    ws1.emitOpen();
    ws1.emitEnvelope({
      v: 1,
      id: "h-w-run-1",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 10,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    mod.ui.setRepos(
      [
        {
          repoId: "repo-1",
          name: "remoru",
          defaultBranch: "main",
          harness: "pi",
          status: "ready",
        },
      ],
      {
        "repo-1": [{ branch: "main", isMain: false, sessionId: "sess-run-dedup" }],
      },
    );
    document
      .querySelector<HTMLButtonElement>('.worktree[data-repo="repo-1"][data-branch="main"]')!
      .click();

    const firstHist = ws1.sentEnvelopes().find((e) => e.type === "hist.load")!;
    ws1.emitEnvelope({
      v: 1,
      id: "h-hl-run-1",
      type: "hist.load",
      ref: firstHist.id,
      seq: null,
      data: {
        messages: [
          {
            seq: 10,
            role: "user",
            kind: "chat",
            content: "既存の会話",
            harness: null,
            model: null,
            effort: null,
            status: "complete",
            exitCode: null,
            outputBytes: null,
            outputTruncated: null,
            createdAt: "2026-01-01T00:00:10Z",
            parts: null,
          },
        ],
        oldestSeq: 10,
        hasMore: true,
      } satisfies HistLoadResponse,
      error: null,
    });

    // !sleep 30 を実行中にする（終了させない）
    const input = document.getElementById("input") as HTMLTextAreaElement;
    input.value = "!sleep 30";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }),
    );
    const execReq = ws1.sentEnvelopes().find((e) => e.type === "shell.exec")!;
    ws1.emitEnvelope({
      v: 1,
      id: "h-exec-run-1",
      type: "shell.exec",
      ref: execReq.id,
      seq: null,
      data: { runId: "run-still-running" },
      error: null,
    });

    const threadEl = document.getElementById("thread")!;
    expect(threadEl.querySelectorAll(".msg-shell")).toHaveLength(1);

    // 切断 → 再接続で running を含む hist.load が返る
    ws1.close();
    vi.advanceTimersByTime(1000);
    const ws2 = BootstrapFakeWebSocket.instances[1];
    ws2.emitOpen();
    ws2.emitEnvelope({
      v: 1,
      id: "h-w-run-2",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 11,
        capabilities: ["pi"],
        activeRuns: [{ runId: "run-still-running", sessionId: "sess-run-dedup", kind: "shell" }],
      },
      error: null,
    });

    const reloadReq = ws2.sentEnvelopes().find((e) => e.type === "hist.load")!;
    ws2.emitEnvelope({
      v: 1,
      id: "h-hl-run-2",
      type: "hist.load",
      ref: reloadReq.id,
      seq: null,
      data: {
        messages: [
          {
            seq: 11,
            role: "user",
            kind: "shell",
            content: "sleep 30",
            harness: null,
            model: null,
            effort: null,
            status: "running",
            exitCode: null,
            outputBytes: 0,
            outputTruncated: false,
            createdAt: "2026-01-01T00:00:11Z",
            parts: null,
          },
          {
            seq: 10,
            role: "user",
            kind: "chat",
            content: "既存の会話",
            harness: null,
            model: null,
            effort: null,
            status: "complete",
            exitCode: null,
            outputBytes: null,
            outputTruncated: null,
            createdAt: "2026-01-01T00:00:10Z",
            parts: null,
          },
        ],
        oldestSeq: 10,
        hasMore: true,
      } satisfies HistLoadResponse,
      error: null,
    });

    await Promise.resolve();
    await Promise.resolve();

    // 再接続直後に重複しない
    expect(threadEl.querySelectorAll(".msg-shell")).toHaveLength(1);
    expect(threadEl.querySelector('[data-shell-ui="1"][data-run-id="run-still-running"]')).not.toBeNull();

    // 再接続後に言語を変更しても履歴ビュー再描画で重複しない
    mod.ui.openSettingsModal();
    document.querySelector<HTMLButtonElement>('#langSwitch button[data-lang="en"]')!.click();
    await Promise.resolve();
    await Promise.resolve();

    expect(threadEl.querySelectorAll(".msg-shell")).toHaveLength(1);
    expect(threadEl.querySelector('[data-shell-ui="1"][data-run-id="run-still-running"]')).not.toBeNull();

    // さらに追加取得 (hist.more) を挟んでも重複しない
    const loadMoreBtn = threadEl.querySelector<HTMLButtonElement>('[data-role="hist-load-more"]')!;
    expect(loadMoreBtn).not.toBeNull();
    loadMoreBtn.click();
    await Promise.resolve();
    await Promise.resolve();
    const moreReq = ws2.sentEnvelopes().find((e) => e.type === "hist.more")!;
    ws2.emitEnvelope({
      v: 1,
      id: "h-hm-run-1",
      type: "hist.more",
      ref: moreReq.id,
      seq: null,
      data: {
        messages: [
          {
            seq: 9,
            role: "user",
            kind: "chat",
            content: "古い会話",
            harness: null,
            model: null,
            effort: null,
            status: "complete",
            exitCode: null,
            outputBytes: null,
            outputTruncated: null,
            createdAt: "2026-01-01T00:00:09Z",
            parts: null,
          },
        ],
        oldestSeq: 9,
        hasMore: false,
      } satisfies HistLoadResponse,
      error: null,
    });
    await Promise.resolve();
    await Promise.resolve();

    expect(threadEl.textContent).toContain("古い会話");
    expect(threadEl.querySelectorAll(".msg-shell")).toHaveLength(1);
    expect(threadEl.querySelector('[data-shell-ui="1"][data-run-id="run-still-running"]')).not.toBeNull();
  });

  it("16. (指摘3) 起動コード経由で初回取得後に完了したシェルカードは hist.more の追加取得後も消えずに残る", async () => {
    vi.useFakeTimers();
    mountIndexBody();
    localStorage.setItem(TOKEN_STORAGE_KEY, "tok-hist-more-keep");
    globalThis.WebSocket = BootstrapFakeWebSocket as unknown as typeof WebSocket;

    const mod = await import("../src/main");
    cleanups.push(() => {
      mod.bridge.dispose();
      mod.uiClient.dispose();
      mod.shellUi.destroy();
      mod.historyView?.dispose();
      mod.connectView.dispose();
      mod.ui.destroy();
    });

    const ws1 = BootstrapFakeWebSocket.instances[0];
    ws1.emitOpen();
    ws1.emitEnvelope({
      v: 1,
      id: "h-w-more-1",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 10,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    mod.ui.setRepos(
      [
        {
          repoId: "repo-1",
          name: "remoru",
          defaultBranch: "main",
          harness: "pi",
          status: "ready",
        },
      ],
      {
        "repo-1": [{ branch: "main", isMain: false, sessionId: "sess-more-keep" }],
      },
    );
    document
      .querySelector<HTMLButtonElement>('.worktree[data-repo="repo-1"][data-branch="main"]')!
      .click();

    const firstHist = ws1.sentEnvelopes().find((e) => e.type === "hist.load")!;
    ws1.emitEnvelope({
      v: 1,
      id: "h-hl-more-1",
      type: "hist.load",
      ref: firstHist.id,
      seq: null,
      data: {
        messages: [
          {
            seq: 10,
            role: "user",
            kind: "chat",
            content: "直近の会話",
            harness: null,
            model: null,
            effort: null,
            status: "complete",
            exitCode: null,
            outputBytes: null,
            outputTruncated: null,
            createdAt: "2026-01-01T00:00:10Z",
            parts: null,
          },
        ],
        oldestSeq: 10,
        hasMore: true,
      } satisfies HistLoadResponse,
      error: null,
    });

    // 初回取得後に !echo done を実行して完了させる
    const input = document.getElementById("input") as HTMLTextAreaElement;
    input.value = "!echo done";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }),
    );
    const execReq = ws1.sentEnvelopes().find((e) => e.type === "shell.exec")!;
    ws1.emitEnvelope({
      v: 1,
      id: "h-exec-more-1",
      type: "shell.exec",
      ref: execReq.id,
      seq: null,
      data: { runId: "run-done-after-load" },
      error: null,
    });
    ws1.emitEnvelope({
      v: 1,
      id: "h-chunk-more-1",
      type: "shell.chunk",
      ref: null,
      seq: null,
      data: { sessionId: "sess-more-keep", runId: "run-done-after-load", data: "done-output\n" },
      error: null,
    });
    ws1.emitEnvelope({
      v: 1,
      id: "h-exit-more-1",
      type: "shell.exit",
      ref: null,
      seq: 11,
      data: {
        sessionId: "sess-more-keep",
        runId: "run-done-after-load",
        status: "exited",
        exitCode: 0,
        truncated: false,
      },
      error: null,
    });

    const threadEl = document.getElementById("thread")!;
    expect(
      threadEl.querySelector('[data-shell-ui="1"][data-run-id="run-done-after-load"]'),
    ).not.toBeNull();

    // 古い履歴を hist.more で追加取得する（過去の同名コマンド seq: 8 を含めても新カードは消えない）
    const loadMoreBtn = threadEl.querySelector<HTMLButtonElement>('[data-role="hist-load-more"]')!;
    loadMoreBtn.click();
    // 実環境と同じく、クリック直後の読み込み中描画のマイクロタスク後に応答が届く
    await Promise.resolve();
    await Promise.resolve();
    const moreReq = ws1.sentEnvelopes().find((e) => e.type === "hist.more")!;
    ws1.emitEnvelope({
      v: 1,
      id: "h-hm-more-1",
      type: "hist.more",
      ref: moreReq.id,
      seq: null,
      data: {
        messages: [
          {
            seq: 9,
            role: "user",
            kind: "chat",
            content: "過去の会話",
            harness: null,
            model: null,
            effort: null,
            status: "complete",
            exitCode: null,
            outputBytes: null,
            outputTruncated: null,
            createdAt: "2026-01-01T00:00:09Z",
            parts: null,
          },
          {
            seq: 8,
            role: "user",
            kind: "shell",
            content: "echo done",
            harness: null,
            model: null,
            effort: null,
            status: "complete",
            exitCode: 0,
            outputBytes: 5,
            outputTruncated: false,
            createdAt: "2026-01-01T00:00:08Z",
            parts: null,
          },
        ],
        oldestSeq: 8,
        hasMore: false,
      } satisfies HistLoadResponse,
      error: null,
    });
    await Promise.resolve();
    await Promise.resolve();

    // 過去の履歴（seq: 8, 9）が追加されつつ、初回取得後に完了したライブカード（done-output）も残っていること
    expect(threadEl.textContent).toContain("過去の会話");
    expect(threadEl.querySelector('.hist-shell-fallback[data-seq="8"]')).not.toBeNull();
    const liveCard = threadEl.querySelector(
      '[data-shell-ui="1"][data-run-id="run-done-after-load"]',
    );
    expect(liveCard).not.toBeNull();
    expect(liveCard?.textContent).toContain("done-output");

    // その後、再接続の hist.load で対応する seq: 11 が届いたときだけライブカードが履歴へ置き換わる
    ws1.close();
    vi.advanceTimersByTime(1000);
    const ws2 = BootstrapFakeWebSocket.instances[1];
    ws2.emitOpen();
    ws2.emitEnvelope({
      v: 1,
      id: "h-w-more-2",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 11,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });
    const reloadReq = ws2.sentEnvelopes().find((e) => e.type === "hist.load")!;
    ws2.emitEnvelope({
      v: 1,
      id: "h-hl-more-2",
      type: "hist.load",
      ref: reloadReq.id,
      seq: null,
      data: {
        messages: [
          {
            seq: 11,
            role: "user",
            kind: "shell",
            content: "echo done",
            harness: null,
            model: null,
            effort: null,
            status: "complete",
            exitCode: 0,
            outputBytes: 12,
            outputTruncated: false,
            createdAt: "2026-01-01T00:00:11Z",
            parts: null,
          },
          {
            seq: 10,
            role: "user",
            kind: "chat",
            content: "直近の会話",
            harness: null,
            model: null,
            effort: null,
            status: "complete",
            exitCode: null,
            outputBytes: null,
            outputTruncated: null,
            createdAt: "2026-01-01T00:00:10Z",
            parts: null,
          },
        ],
        oldestSeq: 10,
        hasMore: true,
      } satisfies HistLoadResponse,
      error: null,
    });
    await Promise.resolve();
    await Promise.resolve();

    expect(threadEl.querySelectorAll(".msg-shell")).toHaveLength(1);
    expect(threadEl.querySelector('.hist-shell-fallback[data-seq="11"]')).not.toBeNull();
    expect(
      threadEl.querySelector('[data-shell-ui="1"][data-run-id="run-done-after-load"]'),
    ).toBeNull();
  });
});
