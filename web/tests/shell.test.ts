import { afterEach, beforeEach, describe, expect, it } from "vitest";
import html from "../index.html?raw";
import { t } from "../src/core";
import type {
  Envelope,
  HistMessage,
  ShellAbort,
  ShellChunk,
  ShellExec,
  ShellExit,
} from "../src/protocol.gen";
import {
  DEFAULT_MAX_OUTPUT_BYTES,
  mountShellUi,
  type ShellTransport,
  type ShellUiController,
} from "../src/shell";
import { initUi, type UiController } from "../src/layout";

interface SentMessage {
  id: string;
  type: string;
  data: unknown;
}

class FakeShellTransport implements ShellTransport {
  sent: SentMessage[] = [];
  private listeners = new Set<(env: Envelope) => void>();
  private seq = 0;

  send(type: string, data: unknown): string | null {
    this.seq += 1;
    const id = `c-${String(this.seq).padStart(6, "0")}`;
    this.sent.push({ id, type, data });
    return id;
  }

  onMessage(listener: (env: Envelope) => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  emit(env: Envelope): void {
    for (const listener of this.listeners) {
      listener(env);
    }
  }
}

function mountBody(): void {
  const body = html
    .replace(/^[\s\S]*<body>/, "")
    .replace(/<\/body>[\s\S]*$/, "")
    .replace(/<script[\s\S]*?<\/script>/g, "");
  document.body.innerHTML = body;
}

function makeEnvelope(partial: Partial<Envelope> & { type: string; data: unknown }): Envelope {
  return {
    v: 1,
    id: partial.id ?? "h-000001",
    type: partial.type,
    ref: partial.ref ?? null,
    seq: partial.seq ?? null,
    data: partial.data,
    error: partial.error ?? null,
  };
}

describe("SCR-005 シェルモードとシェルカード", () => {
  let transport: FakeShellTransport;
  let controller: ShellUiController | null = null;
  let uiController: UiController | null = null;

  beforeEach(() => {
    localStorage.clear();
    mountBody();
    transport = new FakeShellTransport();
  });

  afterEach(() => {
    controller?.destroy();
    controller = null;
    uiController?.destroy();
    uiController = null;
  });

  it("! で始まる入力でシェルモードになり、配色反転・等幅・実行先表示・effort 非表示になる", () => {
    controller = mountShellUi({
      transport,
      lang: "ja",
      sessionId: "sess-1",
      cwd: "/home/user/remoru/repos/demo",
    });

    const composer = document.getElementById("composer") as HTMLElement;
    const input = document.getElementById("input") as HTMLTextAreaElement;
    const effort = document.getElementById("effort") as HTMLElement;
    const badgeLabel = document.getElementById("shellBadgeLabel") as HTMLElement;
    const shellWhere = document.getElementById("shellWhere") as HTMLElement;

    expect(composer.classList.contains("shell-mode")).toBe(false);
    expect(effort.hidden).toBe(false);

    // ! で始まる入力を入れる
    input.value = "!ls -la";
    input.dispatchEvent(new Event("input", { bubbles: true }));

    expect(composer.classList.contains("shell-mode")).toBe(true);
    expect(composer.dataset.mode).toBe("shell");
    expect(effort.hidden).toBe(true);
    expect(badgeLabel.textContent).toBe(t("ja", "shell.mode"));
    expect(shellWhere.textContent).toBe(
      t("ja", "chat.shellWhere").replace("{path}", "/home/user/remoru/repos/demo"),
    );

    // ! を外すと通常モードに戻る
    input.value = "こんにちは";
    input.dispatchEvent(new Event("input", { bubbles: true }));

    expect(composer.classList.contains("shell-mode")).toBe(false);
    expect(composer.dataset.mode).toBe("chat");
    expect(effort.hidden).toBe(false);
  });

  it("実行中は送信ボタンが「中断」(chat.shellAbort) になり、クリックで shell.abort を送る", () => {
    controller = mountShellUi({
      transport,
      lang: "ja",
      sessionId: "sess-1",
      cwd: "/repo/wt",
    });

    const input = document.getElementById("input") as HTMLTextAreaElement;
    const sendBtn = document.getElementById("send") as HTMLButtonElement;

    input.value = "!sleep 30";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    sendBtn.click();

    expect(transport.sent).toHaveLength(1);
    expect(transport.sent[0].type).toBe("shell.exec");
    expect(transport.sent[0].data).toEqual({
      sessionId: "sess-1",
      command: "sleep 30",
    } satisfies ShellExec);

    // ホストから runId が返る
    transport.emit(
      makeEnvelope({
        type: "shell.exec",
        ref: transport.sent[0].id,
        data: { runId: "run-001" },
      }),
    );

    // 実行中は送信ボタンが「中断」になり、押せる状態であること
    expect(sendBtn.disabled).toBe(false);
    expect(sendBtn.textContent).toContain(t("ja", "chat.shellAbort"));
    expect(sendBtn.getAttribute("aria-label")).toBe(t("ja", "chat.shellAbort"));
    expect(sendBtn.classList.contains("shell-abort")).toBe(true);

    // クリックすると shell.abort を送る
    sendBtn.click();
    expect(transport.sent).toHaveLength(2);
    expect(transport.sent[1].type).toBe("shell.abort");
    expect(transport.sent[1].data).toEqual({ runId: "run-001" } satisfies ShellAbort);

    // 終了イベントで通常ボタンに戻る
    transport.emit(
      makeEnvelope({
        type: "shell.exit",
        seq: 2,
        data: {
          sessionId: "sess-1",
          runId: "run-001",
          status: "aborted",
          exitCode: null,
          truncated: false,
        } satisfies ShellExit,
      }),
    );

    expect(sendBtn.classList.contains("shell-abort")).toBe(false);
    expect(sendBtn.getAttribute("aria-label")).toBe(t("ja", "chat.send"));
    const status = document.querySelector(".msg-shell .shell-status") as HTMLElement;
    expect(status.classList.contains("err")).toBe(true);
    expect(status.textContent).toBe(t("ja", "shell.aborted"));
  });

  it("カードに cwd と exit code を出し、0 は緑・それ以外は赤・実行中は「実行中」を出す", () => {
    controller = mountShellUi({
      transport,
      lang: "ja",
      sessionId: "sess-1",
      cwd: "/work/demo",
    });

    const input = document.getElementById("input") as HTMLTextAreaElement;
    const sendBtn = document.getElementById("send") as HTMLButtonElement;

    // 1) exit 0 のコマンド
    input.value = "!echo ok";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    sendBtn.click();

    transport.emit(
      makeEnvelope({
        type: "shell.exec",
        ref: transport.sent[0].id,
        data: { runId: "run-ok" },
      }),
    );

    const cards1 = document.querySelectorAll(".msg-shell");
    expect(cards1).toHaveLength(1);
    const okCard = cards1[0] as HTMLElement;
    expect(okCard.querySelector(".cmd")?.textContent).toBe("echo ok");
    expect(okCard.querySelector(".cwd")?.textContent).toBe("/work/demo");
    const runningStatus = okCard.querySelector(".shell-status") as HTMLElement;
    expect(runningStatus.classList.contains("running")).toBe(true);
    expect(runningStatus.textContent).toContain(t("ja", "shell.running"));

    transport.emit(
      makeEnvelope({
        type: "shell.exit",
        seq: 1,
        data: {
          sessionId: "sess-1",
          runId: "run-ok",
          status: "exited",
          exitCode: 0,
          truncated: false,
        } satisfies ShellExit,
      }),
    );

    const okStatus = okCard.querySelector(".shell-status") as HTMLElement;
    expect(okStatus.classList.contains("ok")).toBe(true);
    expect(okStatus.classList.contains("err")).toBe(false);
    expect(okStatus.textContent).toBe(t("ja", "shell.exit").replace("{code}", "0"));

    // 2) 非 0 終了のコマンド
    input.value = "!exit 2";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    sendBtn.click();

    transport.emit(
      makeEnvelope({
        type: "shell.exec",
        ref: transport.sent[1].id,
        data: { runId: "run-err" },
      }),
    );
    transport.emit(
      makeEnvelope({
        type: "shell.exit",
        seq: 2,
        data: {
          sessionId: "sess-1",
          runId: "run-err",
          status: "exited",
          exitCode: 2,
          truncated: false,
        } satisfies ShellExit,
      }),
    );

    const cards2 = document.querySelectorAll(".msg-shell");
    expect(cards2).toHaveLength(2);
    const errCard = cards2[1] as HTMLElement;
    const errStatus = errCard.querySelector(".shell-status") as HTMLElement;
    expect(errStatus.classList.contains("err")).toBe(true);
    expect(errStatus.classList.contains("ok")).toBe(false);
    expect(errStatus.textContent).toBe(t("ja", "shell.exit").replace("{code}", "2"));
  });

  it("shell.chunk の data を textContent で追記する（HTML / <script> を実行しない）", () => {
    controller = mountShellUi({
      transport,
      lang: "ja",
      sessionId: "sess-1",
      cwd: "/work/demo",
    });

    const input = document.getElementById("input") as HTMLTextAreaElement;
    const sendBtn = document.getElementById("send") as HTMLButtonElement;

    input.value = "!cat xss.html";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    sendBtn.click();

    transport.emit(
      makeEnvelope({
        type: "shell.exec",
        ref: transport.sent[0].id,
        data: { runId: "run-xss" },
      }),
    );

    const payload1 = "<script>window.__remoruXss = true;</script>";
    const payload2 = '<img src="x" onerror="window.__remoruXss = true">';
    transport.emit(
      makeEnvelope({
        type: "shell.chunk",
        data: {
          sessionId: "sess-1",
          runId: "run-xss",
          data: payload1,
        } satisfies ShellChunk,
      }),
    );
    transport.emit(
      makeEnvelope({
        type: "shell.chunk",
        data: {
          sessionId: "sess-1",
          runId: "run-xss",
          data: payload2,
        } satisfies ShellChunk,
      }),
    );

    const out = document.querySelector(".msg-shell .shell-out") as HTMLElement;
    expect(out).not.toBeNull();
    expect(out.querySelector("script")).toBeNull();
    expect(out.querySelector("img")).toBeNull();
    expect(out.textContent).toBe(payload1 + payload2);
    expect((window as unknown as { __remoruXss?: boolean }).__remoruXss).toBeUndefined();
  });

  it("truncated が true のとき shell.truncated の案内を出す", () => {
    controller = mountShellUi({
      transport,
      lang: "ja",
      sessionId: "sess-1",
      cwd: "/work/demo",
    });

    const input = document.getElementById("input") as HTMLTextAreaElement;
    const sendBtn = document.getElementById("send") as HTMLButtonElement;

    input.value = "!yes | head -c 11000000";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    sendBtn.click();

    transport.emit(
      makeEnvelope({
        type: "shell.exec",
        ref: transport.sent[0].id,
        data: { runId: "run-trunc" },
      }),
    );
    transport.emit(
      makeEnvelope({
        type: "shell.chunk",
        data: {
          sessionId: "sess-1",
          runId: "run-trunc",
          data: "tail-output\n",
        } satisfies ShellChunk,
      }),
    );
    transport.emit(
      makeEnvelope({
        type: "shell.exit",
        seq: 3,
        data: {
          sessionId: "sess-1",
          runId: "run-trunc",
          status: "exited",
          exitCode: 0,
          truncated: true,
        } satisfies ShellExit,
      }),
    );

    const notice = document.querySelector(".msg-shell .shell-truncated") as HTMLElement;
    expect(notice).not.toBeNull();
    expect(notice.textContent).toBe(t("ja", "shell.truncated"));
  });

  it("IME 変換中の Enter では送信しない", () => {
    controller = mountShellUi({
      transport,
      lang: "ja",
      sessionId: "sess-1",
      cwd: "/work/demo",
    });

    const input = document.getElementById("input") as HTMLTextAreaElement;
    input.value = "!echo test";
    input.dispatchEvent(new Event("input", { bubbles: true }));

    const ev = new KeyboardEvent("keydown", {
      key: "Enter",
      bubbles: true,
      cancelable: true,
      isComposing: true,
    });
    input.dispatchEvent(ev);

    expect(transport.sent).toHaveLength(0);
  });

  it("表示出力がバイト上限を超えると古い出力を削除し shell.truncated の案内を出す", () => {
    expect(DEFAULT_MAX_OUTPUT_BYTES).toBe(10 * 1024 * 1024);

    controller = mountShellUi({
      transport,
      lang: "ja",
      sessionId: "sess-1",
      cwd: "/work/demo",
      maxOutputBytes: 24,
    });

    const input = document.getElementById("input") as HTMLTextAreaElement;
    const sendBtn = document.getElementById("send") as HTMLButtonElement;

    input.value = "!seq 1 100";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    sendBtn.click();

    transport.emit(
      makeEnvelope({
        type: "shell.exec",
        ref: transport.sent[0].id,
        data: { runId: "run-cap" },
      }),
    );

    // 合計 40 バイト超を複数チャンク（マルチバイト UTF-8 含む）で流す
    const chunks = ["HEAD_0123456789\n", "あいうえお\n", "MIDDLE_9876\n", "TAIL_OK\n"];
    for (const data of chunks) {
      transport.emit(
        makeEnvelope({
          type: "shell.chunk",
          data: {
            sessionId: "sess-1",
            runId: "run-cap",
            data,
          } satisfies ShellChunk,
        }),
      );
    }

    const out = document.querySelector(".msg-shell .shell-out") as HTMLElement;
    expect(out).not.toBeNull();
    const retainedText = out.textContent ?? "";
    const retainedBytes = new TextEncoder().encode(retainedText).byteLength;
    expect(retainedBytes).toBeLessThanOrEqual(24);
    expect(retainedText).not.toContain("HEAD_0123456789");
    expect(retainedText.endsWith("TAIL_OK\n")).toBe(true);
    expect(retainedText).not.toContain("\uFFFD");

    const notice = document.querySelector(".msg-shell .shell-truncated") as HTMLElement;
    expect(notice).not.toBeNull();
    expect(notice.textContent).toBe(t("ja", "shell.truncated"));

    // 単一チャンク自体が上限を超える場合（サロゲートペア含む）も文字化けせず末尾だけ残る
    transport.emit(
      makeEnvelope({
        type: "shell.chunk",
        data: {
          sessionId: "sess-1",
          runId: "run-cap",
          data: "0123456789あいうえお😀END!",
        } satisfies ShellChunk,
      }),
    );
    const afterBig = out.textContent ?? "";
    expect(new TextEncoder().encode(afterBig).byteLength).toBeLessThanOrEqual(24);
    expect(afterBig.endsWith("😀END!")).toBe(true);
    expect(afterBig).not.toContain("\uFFFD");
  });

  it("終了した run は管理用 Map から除去され、繰り返し実行しても増え続けない", () => {
    controller = mountShellUi({
      transport,
      lang: "ja",
      sessionId: "sess-1",
      cwd: "/work/demo",
    });

    const input = document.getElementById("input") as HTMLTextAreaElement;
    const sendBtn = document.getElementById("send") as HTMLButtonElement;

    for (let i = 1; i <= 3; i += 1) {
      input.value = `!echo run-${i}`;
      input.dispatchEvent(new Event("input", { bubbles: true }));
      sendBtn.click();

      const req = transport.sent[transport.sent.length - 1];
      const runId = `run-cleanup-${i}`;
      transport.emit(
        makeEnvelope({
          type: "shell.exec",
          ref: req.id,
          data: { runId },
        }),
      );
      transport.emit(
        makeEnvelope({
          type: "shell.chunk",
          data: {
            sessionId: "sess-1",
            runId,
            data: `out-${i}\n`,
          } satisfies ShellChunk,
        }),
      );
      transport.emit(
        makeEnvelope({
          type: "shell.exit",
          seq: i,
          data: {
            sessionId: "sess-1",
            runId,
            status: "exited",
            exitCode: 0,
            truncated: false,
          } satisfies ShellExit,
        }),
      );
    }

    // 終了後は管理用 Map が空であること
    expect(controller.getTrackedRunCount()).toBe(0);

    // 終了済み runId に対する重複・遅延 shell.exit は Map から除去済みのため無視されること
    transport.emit(
      makeEnvelope({
        type: "shell.exit",
        seq: 99,
        data: {
          sessionId: "sess-1",
          runId: "run-cleanup-1",
          status: "aborted",
          exitCode: null,
          truncated: true,
        } satisfies ShellExit,
      }),
    );

    const firstCard = document.querySelector<HTMLElement>('.msg-shell[data-run-id="run-cleanup-1"]');
    expect(firstCard).not.toBeNull();
    const firstStatus = firstCard?.querySelector(".shell-status") as HTMLElement;
    expect(firstStatus.classList.contains("ok")).toBe(true);
    expect(firstStatus.textContent).toBe(t("ja", "shell.exit").replace("{code}", "0"));
    expect(firstCard?.querySelector(".shell-truncated")).toBeNull();
  });

  it("実行中に設定（言語・文字サイズ・テーマ）を変えてもカード・出力・終了状態が残る", async () => {
    uiController = initUi();
    const existingHistory: HistMessage[] = [
      {
        seq: 1,
        role: "user",
        kind: "chat",
        content: "既存の会話",
        harness: null,
        model: null,
        effort: null,
        parts: null,
        status: "complete",
        exitCode: null,
        outputBytes: null,
        outputTruncated: null,
        createdAt: "2026-01-01T00:00:00Z",
      },
    ];
    uiController.renderThreadMessages(existingHistory);

    controller = mountShellUi({
      transport,
      getLang: () => uiController!.getSettings().lang,
      shouldSend: (e) => uiController!.shouldSend(e),
      sessionId: "sess-1",
      cwd: "/work/demo",
    });

    const input = document.getElementById("input") as HTMLTextAreaElement;
    const sendBtn = document.getElementById("send") as HTMLButtonElement;

    input.value = "!long-running-cmd";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    sendBtn.click();

    transport.emit(
      makeEnvelope({
        type: "shell.exec",
        ref: transport.sent[0].id,
        data: { runId: "run-settings" },
      }),
    );
    transport.emit(
      makeEnvelope({
        type: "shell.chunk",
        data: {
          sessionId: "sess-1",
          runId: "run-settings",
          data: "before-settings\n",
        } satisfies ShellChunk,
      }),
    );

    // 実行中に文字サイズ・テーマ・言語を変更して applyI18n() のスレッド再描画を起こす
    uiController.setSettings({ fontSize: "large" });
    uiController.setSettings({ theme: "dark" });
    uiController.setSettings({ lang: "en" });
    await Promise.resolve();

    const cardDuring = document.querySelector<HTMLElement>(
      '#thread .msg-shell[data-run-id="run-settings"]',
    );
    expect(cardDuring).not.toBeNull();
    expect(cardDuring?.querySelector(".shell-out")?.textContent).toBe("before-settings\n");
    expect(cardDuring?.querySelector(".shell-status")?.textContent).toContain(
      t("en", "shell.running"),
    );
    expect(sendBtn.classList.contains("shell-abort")).toBe(true);
    expect(sendBtn.getAttribute("aria-label")).toBe(t("en", "chat.shellAbort"));
    // 既存の会話メッセージも消えていないこと
    expect(document.querySelector("#thread .msg-user")?.textContent).toBe("既存の会話");

    // 続けて chunk と exit が届いても DOM 上の同じカードへ反映されること
    transport.emit(
      makeEnvelope({
        type: "shell.chunk",
        data: {
          sessionId: "sess-1",
          runId: "run-settings",
          data: "after-settings\n",
        } satisfies ShellChunk,
      }),
    );
    transport.emit(
      makeEnvelope({
        type: "shell.exit",
        seq: 10,
        data: {
          sessionId: "sess-1",
          runId: "run-settings",
          status: "exited",
          exitCode: 0,
          truncated: false,
        } satisfies ShellExit,
      }),
    );

    const cardAfter = document.querySelector<HTMLElement>(
      '#thread .msg-shell[data-run-id="run-settings"]',
    );
    expect(cardAfter).not.toBeNull();
    expect(cardAfter?.querySelector(".shell-out")?.textContent).toBe(
      "before-settings\nafter-settings\n",
    );
    const statusAfter = cardAfter?.querySelector(".shell-status") as HTMLElement;
    expect(statusAfter.classList.contains("ok")).toBe(true);
    expect(statusAfter.textContent).toBe(t("en", "shell.exit").replace("{code}", "0"));
    expect(sendBtn.classList.contains("shell-abort")).toBe(false);

    // 終了後に再度設定を変えてもカードと出力・終了状態が残ること
    uiController.setSettings({ lang: "ja", theme: "light" });
    await Promise.resolve();

    const cardPostExit = document.querySelector<HTMLElement>(
      '#thread .msg-shell[data-run-id="run-settings"]',
    );
    expect(cardPostExit).not.toBeNull();
    expect(cardPostExit?.querySelector(".shell-out")?.textContent).toBe(
      "before-settings\nafter-settings\n",
    );
    expect(cardPostExit?.querySelector(".shell-status")?.textContent).toBe(
      t("ja", "shell.exit").replace("{code}", "0"),
    );
  });

  it("空スレッドで設定変更直後に同期的に chunk / exit が届いてもカードと出力を復元する", () => {
    uiController = initUi();
    controller = mountShellUi({
      transport,
      getLang: () => uiController!.getSettings().lang,
      shouldSend: (e) => uiController!.shouldSend(e),
      sessionId: "sess-1",
      cwd: "/work/demo",
    });

    const input = document.getElementById("input") as HTMLTextAreaElement;
    const sendBtn = document.getElementById("send") as HTMLButtonElement;

    input.value = "!echo sync";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    sendBtn.click();

    transport.emit(
      makeEnvelope({
        type: "shell.exec",
        ref: transport.sent[0].id,
        data: { runId: "run-sync" },
      }),
    );
    transport.emit(
      makeEnvelope({
        type: "shell.chunk",
        data: {
          sessionId: "sess-1",
          runId: "run-sync",
          data: "part1\n",
        } satisfies ShellChunk,
      }),
    );

    // applyI18n() が renderEmptyThread() で #thread を差し替えた直後に microtask を待たず chunk / exit が届く
    uiController.setSettings({ lang: "en", theme: "dark" });

    transport.emit(
      makeEnvelope({
        type: "shell.chunk",
        data: {
          sessionId: "sess-1",
          runId: "run-sync",
          data: "part2\n",
        } satisfies ShellChunk,
      }),
    );
    transport.emit(
      makeEnvelope({
        type: "shell.exit",
        seq: 11,
        data: {
          sessionId: "sess-1",
          runId: "run-sync",
          status: "exited",
          exitCode: 0,
          truncated: false,
        } satisfies ShellExit,
      }),
    );

    const card = document.querySelector<HTMLElement>('#thread .msg-shell[data-run-id="run-sync"]');
    expect(card).not.toBeNull();
    expect(card?.querySelector(".shell-out")?.textContent).toBe("part1\npart2\n");
    expect(card?.querySelector(".shell-status")?.textContent).toBe(
      t("en", "shell.exit").replace("{code}", "0"),
    );
    expect(controller.getTrackedRunCount()).toBe(0);
  });

  it("ワークツリーを選んでいないときと切断中は、送信ボタンを押せず Enter でも送らない", () => {
    let connected = true;
    controller = mountShellUi({
      transport,
      lang: "ja",
      sessionId: null,
      isConnected: () => connected,
    });
    const input = document.getElementById("input") as HTMLTextAreaElement;
    const sendBtn = document.getElementById("send") as HTMLButtonElement;

    input.value = "!ls";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    expect(sendBtn.disabled).toBe(true);
    expect(controller.submitCommand("ls")).toBe(false);

    controller.setSession("sess-1", "/repo/wt");
    expect(sendBtn.disabled).toBe(false);

    connected = false;
    controller.setLang("ja");
    expect(sendBtn.disabled).toBe(true);
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    expect(controller.submitCommand("ls")).toBe(false);
    expect(controller.getTrackedRunCount()).toBe(0);
  });
});
