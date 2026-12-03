import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import indexHtml from "../index.html?raw";
import { t, type Lang } from "../src/i18n";
import type {
  Envelope,
  ErrorBody,
  FileListResponse,
  FileReadResponse,
  HistMessage,
} from "../src/protocol.gen";
import {
  applyTabIndent,
  lineDiff,
  mountFilesUi,
  sha256Hex,
  type FilesUiController,
  type FilesUiTransport,
} from "../src/files-ui";

type RequestMock = ReturnType<typeof vi.fn<(type: string, data: unknown) => Promise<unknown>>>;

interface FakeTransport extends FilesUiTransport {
  request: RequestMock & FilesUiTransport["request"];
  emit: (env: Envelope) => void;
}

function createFakeTransport(): FakeTransport {
  const listeners = new Set<(env: Envelope) => void>();
  const request = vi.fn<(type: string, data: unknown) => Promise<unknown>>() as RequestMock &
    FilesUiTransport["request"];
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
  };
}

function makeEnvelope(type: string, data: unknown, overrides: Partial<Envelope> = {}): Envelope {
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

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function loadBodyFromIndexHtml(): void {
  const match = indexHtml.match(/<body[^>]*>([\s\S]*?)<\/body>/i);
  const bodyHtml = (match ? match[1] : indexHtml).replace(
    /<script\b[^>]*>[\s\S]*?<\/script>/gi,
    "",
  );
  document.body.innerHTML = bodyHtml;
  document.body.className = "";
}

async function flushMicrotasks(times = 4): Promise<void> {
  for (let i = 0; i < times; i += 1) {
    await Promise.resolve();
  }
}

describe("Web ファイルツリー・エディタ・衝突確認 (#19)", () => {
  let ctrl: FilesUiController | null = null;
  let transport: FakeTransport;
  let lang: Lang;
  let connected: boolean;
  let filesOpen: boolean;
  let historyMessages: HistMessage[];

  function setup(opts?: {
    connected?: boolean;
    filesOpen?: boolean;
    lang?: Lang;
    history?: HistMessage[];
  }): FilesUiController {
    lang = opts?.lang ?? "ja";
    connected = opts?.connected ?? true;
    filesOpen = opts?.filesOpen ?? true;
    historyMessages = opts?.history ?? [];
    document.body.classList.toggle("files-open", filesOpen);

    ctrl = mountFilesUi({
      transport,
      filesBodyEl: document.getElementById("filesBody")!,
      threadEl: document.getElementById("thread")!,
      conflictModalEl: document.getElementById("fileConflictModal")!,
      getLang: () => lang,
      isConnected: () => connected,
      isFilesOpen: () => filesOpen,
      setFilesOpen: (open) => {
        filesOpen = open;
        document.body.classList.toggle("files-open", open);
      },
      getHistoryMessages: () => historyMessages,
    });
    return ctrl;
  }

  beforeEach(() => {
    loadBodyFromIndexHtml();
    transport = createFakeTransport();
  });

  afterEach(() => {
    ctrl?.destroy();
    ctrl = null;
    document.body.innerHTML = "";
    document.body.className = "";
  });

  describe("1. 純粋関数（lineDiff / applyTabIndent / sha256Hex）", () => {
    it("lineDiff が追加行番号と増減行数を正しく返す", () => {
      const d = lineDiff("a\nb\nc\n", "a\nx\ny\nc\n");
      expect(d.add).toBe(2);
      expect(d.del).toBe(1);
      expect(Array.from(d.added).sort((x, y) => x - y)).toEqual([2, 3]);

      const same = lineDiff("same\n", "same\n");
      expect(same.add).toBe(0);
      expect(same.del).toBe(0);
      expect(same.added.size).toBe(0);
    });

    it("applyTabIndent が単一行・複数行の Tab（2字下げ）と Shift+Tab（2字戻し）を処理する", () => {
      // 単一行 Tab
      expect(applyTabIndent("hello", 0, 0, false)).toEqual({
        value: "  hello",
        selectionStart: 2,
        selectionEnd: 2,
      });

      // 複数行選択 Tab
      expect(applyTabIndent("a\nb\nc", 0, 3, false)).toEqual({
        value: "  a\n  b\nc",
        selectionStart: 2,
        selectionEnd: 7,
      });

      // 単一行 Shift+Tab（2スペース）
      expect(applyTabIndent("  hello", 5, 5, true)).toEqual({
        value: "hello",
        selectionStart: 3,
        selectionEnd: 3,
      });

      // 単一行 Shift+Tab（1スペースのみ）
      expect(applyTabIndent(" hello", 1, 1, true)).toEqual({
        value: "hello",
        selectionStart: 0,
        selectionEnd: 0,
      });

      // 複数行選択 Shift+Tab
      expect(applyTabIndent("  a\n  b\nc", 0, 7, true)).toEqual({
        value: "a\nb\nc",
        selectionStart: 0,
        selectionEnd: 3,
      });
    });

    it("sha256Hex が UTF-8 文字列の SHA-256（16進小文字）を返す", () => {
      expect(sha256Hex("")).toBe(
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
      );
      expect(sha256Hex("hello")).toBe(
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
      );
    });
  });

  describe("2. SCR-011 ファイルツリー（M・●・閉じたフォルダの変更の点・階層展開）", () => {
    it("フォルダ先・名前順で描画し、フォルダ展開で子階層を file.list で取得する", async () => {
      transport.request.mockImplementation(async (type, data) => {
        if (type === "file.list") {
          const req = data as { sessionId: string; path: string };
          if (req.path === "") {
            return {
              entries: [
                { name: "README.md", kind: "file" },
                { name: "src", kind: "dir" },
                { name: "package.json", kind: "file" },
              ],
            } satisfies FileListResponse;
          }
          if (req.path === "src") {
            return {
              entries: [
                { name: "main.ts", kind: "file" },
                { name: "pages", kind: "dir" },
              ],
            } satisfies FileListResponse;
          }
        }
        return {};
      });

      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();

      const filesBody = document.getElementById("filesBody")!;
      const nodes = Array.from(filesBody.querySelectorAll<HTMLButtonElement>(".fnode"));
      expect(nodes.map((n) => n.querySelector(".fname")?.textContent)).toEqual([
        "src",
        "package.json",
        "README.md",
      ]);

      // src フォルダをクリックして展開
      const srcBtn = filesBody.querySelector<HTMLButtonElement>('button[data-dir="src"]')!;
      srcBtn.click();
      await flushMicrotasks();

      expect(transport.request).toHaveBeenCalledWith("file.list", {
        sessionId: "sess-1",
        path: "src",
      });

      const expandedNames = Array.from(
        filesBody.querySelectorAll<HTMLButtonElement>(".fnode .fname"),
      ).map((el) => el.textContent);
      expect(expandedNames).toEqual(["src", "pages", "main.ts", "package.json", "README.md"]);

      // 再度クリックして閉じる
      filesBody.querySelector<HTMLButtonElement>('button[data-dir="src"]')!.click();
      const collapsedNames = Array.from(
        filesBody.querySelectorAll<HTMLButtonElement>(".fnode .fname"),
      ).map((el) => el.textContent);
      expect(collapsedNames).toEqual(["src", "package.json", "README.md"]);
    });

    it("会話で編集されたファイルに M、閉じた親フォルダに点（.fdot）を表示し、開くと点を消す", async () => {
      transport.request.mockImplementation(async (type, data) => {
        if (type === "file.list") {
          const req = data as { path: string };
          if (req.path === "") {
            return {
              entries: [
                { name: "src", kind: "dir" },
                { name: "README.md", kind: "file" },
              ],
            } satisfies FileListResponse;
          }
          if (req.path === "src") {
            return {
              entries: [{ name: "Login.tsx", kind: "file" }],
            } satisfies FileListResponse;
          }
        }
        return {};
      });

      const ui = setup({
        history: [
          {
            seq: 1,
            role: "assistant",
            kind: "chat",
            content: "",
            harness: "pi",
            model: "m",
            effort: null,
            status: "complete",
            exitCode: null,
            outputBytes: null,
            outputTruncated: null,
            createdAt: "2026-12-03T00:00:00Z",
            parts: [{ kind: "file_edit", path: "src/Login.tsx", added: 12, removed: 2 }],
          },
        ],
      });
      ui.setSession("sess-1");
      await flushMicrotasks();

      const filesBody = document.getElementById("filesBody")!;
      // src が閉じているので .fdot がある
      const srcClosed = filesBody.querySelector<HTMLButtonElement>('button[data-dir="src"]')!;
      expect(srcClosed.querySelector(".fdot")).not.toBeNull();

      // src を開くと .fdot が消え、配下の Login.tsx に M が付く
      srcClosed.click();
      await flushMicrotasks();
      const srcOpen = filesBody.querySelector<HTMLButtonElement>('button[data-dir="src"]')!;
      expect(srcOpen.querySelector(".fdot")).toBeNull();
      const loginNode = filesBody.querySelector<HTMLButtonElement>(
        'button[data-path="src/Login.tsx"]',
      )!;
      expect(loginNode.querySelector(".fmark")?.textContent).toBe("M");

      // README.md には M が付かない
      const readmeNode = filesBody.querySelector<HTMLButtonElement>(
        'button[data-path="README.md"]',
      )!;
      expect(readmeNode.querySelector(".fmark")).toBeNull();
    });

    it("セッション切替中に遅れて届いた古い file.list 応答を捨てる", async () => {
      const list1 = deferred<FileListResponse>();
      const list2 = deferred<FileListResponse>();
      transport.request.mockImplementation((type, data) => {
        if (type === "file.list") {
          const req = data as { sessionId: string };
          return req.sessionId === "sess-1" ? list1.promise : list2.promise;
        }
        return Promise.resolve({});
      });

      const ui = setup();
      ui.setSession("sess-1");
      ui.setSession("sess-2");

      list2.resolve({ entries: [{ name: "second.ts", kind: "file" }] });
      await flushMicrotasks();
      expect(document.getElementById("filesBody")!.textContent).toContain("second.ts");

      list1.resolve({ entries: [{ name: "stale.ts", kind: "file" }] });
      await flushMicrotasks();
      expect(document.getElementById("filesBody")!.textContent).toContain("second.ts");
      expect(document.getElementById("filesBody")!.textContent).not.toContain("stale.ts");
    });

    it("未接続時はオフライン案内を表示する", () => {
      const ui = setup({ connected: false });
      ui.setSession("sess-1");
      expect(document.getElementById("filesBody")!.textContent).toContain(
        t("ja", "files.offline"),
      );
      expect(transport.request).not.toHaveBeenCalled();
    });
  });

  describe("3. SCR-012 エディタ（行番号・未保存・増減行数・Tab/Shift+Tab・Ctrl+S・下書き保持）", () => {
    it("ファイルを開き、行番号・編集による ● と増減行数・XSS 安全性を確認できる", async () => {
      const xssText = '<script>window.__xss=1</script>\n<img src=x onerror="1">';
      transport.request.mockImplementation(async (type) => {
        if (type === "file.list") {
          return { entries: [{ name: "a.ts", kind: "file" }] } satisfies FileListResponse;
        }
        if (type === "file.read") {
          return { path: "a.ts", rev: "rev-1", content: xssText } satisfies FileReadResponse;
        }
        return {};
      });

      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();

      const filesBody = document.getElementById("filesBody")!;
      filesBody.querySelector<HTMLButtonElement>('button[data-path="a.ts"]')!.click();
      await flushMicrotasks();

      // HTML として解釈されないこと
      expect(filesBody.querySelector("script")).toBeNull();
      expect(filesBody.querySelector("img")).toBeNull();

      const ta = filesBody.querySelector<HTMLTextAreaElement>(".ed-text")!;
      expect(ta.value).toBe(xssText);

      // 行番号は 2 行、未保存 ● は非表示、行数が表示される
      expect(filesBody.querySelectorAll(".ed-gutter > div")).toHaveLength(2);
      const dirtyEl = filesBody.querySelector<HTMLElement>(".fview-dirty")!;
      expect(dirtyEl.hidden).toBe(true);
      expect(filesBody.querySelector(".fview-stat .lines")?.textContent).toBe("2 行");

      // 編集して1行足す → ● 表示、行番号 3 行、+1 −0、追加行に .added
      ta.value = `${xssText}\nconst ok = true;`;
      ta.dispatchEvent(new Event("input", { bubbles: true }));

      expect(dirtyEl.hidden).toBe(false);
      expect(filesBody.querySelectorAll(".ed-gutter > div")).toHaveLength(3);
      expect(filesBody.querySelectorAll(".ed-gutter > div")[2].classList.contains("added")).toBe(
        true,
      );
      expect(filesBody.querySelector(".fview-stat .add")?.textContent).toBe("+1");
      expect(filesBody.querySelector(".fview-stat .del")?.textContent).toBe("−0");

      // 元に戻すと ● が消える
      ta.value = xssText;
      ta.dispatchEvent(new Event("input", { bubbles: true }));
      expect(dirtyEl.hidden).toBe(true);
      expect(ui.hasDraft("sess-1", "a.ts")).toBe(false);
    });

    it("Tab で 2 字下げ、Shift+Tab で 2 字戻しを行い、IME 変換中は介入しない", async () => {
      transport.request.mockImplementation(async (type) => {
        if (type === "file.list") {
          return { entries: [{ name: "code.ts", kind: "file" }] } satisfies FileListResponse;
        }
        if (type === "file.read") {
          return { path: "code.ts", rev: "rev-1", content: "line1\nline2" } satisfies FileReadResponse;
        }
        return {};
      });

      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();
      await ui.openFile("code.ts");

      const ta = document.querySelector<HTMLTextAreaElement>(".ed-text")!;
      ta.focus();
      ta.setSelectionRange(0, 0);

      // Tab → 先頭に 2 スペース
      const tabEv = new KeyboardEvent("keydown", {
        key: "Tab",
        bubbles: true,
        cancelable: true,
      });
      ta.dispatchEvent(tabEv);
      expect(tabEv.defaultPrevented).toBe(true);
      expect(ta.value).toBe("  line1\nline2");

      // Shift+Tab → 2 スペース戻る
      const shiftTabEv = new KeyboardEvent("keydown", {
        key: "Tab",
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      });
      ta.dispatchEvent(shiftTabEv);
      expect(shiftTabEv.defaultPrevented).toBe(true);
      expect(ta.value).toBe("line1\nline2");

      // IME 変換中は Tab を横取りしない
      const composingEv = new KeyboardEvent("keydown", {
        key: "Tab",
        isComposing: true,
        bubbles: true,
        cancelable: true,
      });
      ta.dispatchEvent(composingEv);
      expect(composingEv.defaultPrevented).toBe(false);
    });

    it("Ctrl+S で file.save を送り、保存成功で ● を消して baseRev を更新する", async () => {
      transport.request.mockImplementation(async (type) => {
        if (type === "file.list") {
          return { entries: [{ name: "a.ts", kind: "file" }] } satisfies FileListResponse;
        }
        if (type === "file.read") {
          return { path: "a.ts", rev: "rev-1", content: "old" } satisfies FileReadResponse;
        }
        if (type === "file.save") {
          return {};
        }
        return {};
      });

      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();
      await ui.openFile("a.ts");

      const ta = document.querySelector<HTMLTextAreaElement>(".ed-text")!;
      ta.value = "new content";
      ta.dispatchEvent(new Event("input", { bubbles: true }));
      expect(ui.hasDraft("sess-1", "a.ts")).toBe(true);

      const saveEv = new KeyboardEvent("keydown", {
        key: "s",
        ctrlKey: true,
        bubbles: true,
        cancelable: true,
      });
      document.dispatchEvent(saveEv);
      expect(saveEv.defaultPrevented).toBe(true);
      await flushMicrotasks();

      expect(transport.request).toHaveBeenCalledWith("file.save", {
        sessionId: "sess-1",
        path: "a.ts",
        baseRev: "rev-1",
        content: "new content",
      });
      expect(ui.hasDraft("sess-1", "a.ts")).toBe(false);
      expect(document.querySelector<HTMLElement>(".fview-dirty")!.hidden).toBe(true);

      // 次の編集・保存では前回の保存内容の SHA-256 が baseRev になる
      ta.value = "newer content";
      ta.dispatchEvent(new Event("input", { bubbles: true }));
      await ui.saveCurrentFile();

      expect(transport.request).toHaveBeenCalledWith("file.save", {
        sessionId: "sess-1",
        path: "a.ts",
        baseRev: sha256Hex("new content"),
        content: "newer content",
      });
    });

    it("未保存の下書きは別ファイルや別ワークツリーへ移っても残り、ツリーには ● と閉じたフォルダの点が出る", async () => {
      transport.request.mockImplementation(async (type, data) => {
        if (type === "file.list") {
          const req = data as { sessionId: string; path: string };
          if (req.sessionId === "sess-1" && req.path === "") {
            return {
              entries: [
                { name: "src", kind: "dir" },
                { name: "other.ts", kind: "file" },
              ],
            } satisfies FileListResponse;
          }
          if (req.sessionId === "sess-1" && req.path === "src") {
            return { entries: [{ name: "a.ts", kind: "file" }] } satisfies FileListResponse;
          }
          if (req.sessionId === "sess-2" && req.path === "") {
            return { entries: [{ name: "b.ts", kind: "file" }] } satisfies FileListResponse;
          }
        }
        if (type === "file.read") {
          const req = data as { path: string };
          if (req.path === "src/a.ts") {
            return { path: "src/a.ts", rev: "rev-a1", content: "orig-a" } satisfies FileReadResponse;
          }
          if (req.path === "other.ts") {
            return {
              path: "other.ts",
              rev: "rev-o1",
              content: "orig-other",
            } satisfies FileReadResponse;
          }
        }
        return {};
      });

      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();

      // src/a.ts を開いて編集（未保存）
      await ui.openFile("src/a.ts");
      const ta1 = document.querySelector<HTMLTextAreaElement>(".ed-text")!;
      ta1.value = "draft-a";
      ta1.dispatchEvent(new Event("input", { bubbles: true }));

      // 一覧に戻る → src は閉じているので .fdot が付く
      ui.backToTree();
      const filesBody = document.getElementById("filesBody")!;
      expect(filesBody.querySelector('button[data-dir="src"] .fdot')).not.toBeNull();

      // src を開くと src/a.ts に ● (.fdirty) が付く
      filesBody.querySelector<HTMLButtonElement>('button[data-dir="src"]')!.click();
      await flushMicrotasks();
      expect(
        filesBody.querySelector('button[data-path="src/a.ts"] .fdirty')?.textContent,
      ).toBe("●");

      // 別ファイル other.ts を開いてから、別ワークツリー sess-2 に移り、再び sess-1 に戻る
      await ui.openFile("other.ts");
      expect(document.querySelector<HTMLTextAreaElement>(".ed-text")!.value).toBe("orig-other");

      ui.setSession("sess-2");
      await flushMicrotasks();
      expect(filesBody.textContent).toContain("b.ts");

      ui.setSession("sess-1");
      await flushMicrotasks();
      await ui.openFile("src/a.ts");

      // 下書き内容と未保存マークがそのまま復元されている
      const taRestored = document.querySelector<HTMLTextAreaElement>(".ed-text")!;
      expect(taRestored.value).toBe("draft-a");
      expect(document.querySelector<HTMLElement>(".fview-dirty")!.hidden).toBe(false);
    });

    it("バイナリや 2MB 超のファイル（INVALID_PARAM）は開かずエラーを表示し一覧へ戻れる", async () => {
      const invalidErr: ErrorBody = {
        code: "INVALID_PARAM",
        message: "binary file",
        details: null,
      };
      transport.request.mockImplementation(async (type) => {
        if (type === "file.list") {
          return { entries: [{ name: "bin.dat", kind: "file" }] } satisfies FileListResponse;
        }
        if (type === "file.read") {
          throw invalidErr;
        }
        return {};
      });

      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();
      await ui.openFile("bin.dat");

      const filesBody = document.getElementById("filesBody")!;
      expect(filesBody.querySelector(".ed-text")).toBeNull();
      expect(filesBody.textContent).toContain(t("ja", "files.cannotOpen"));

      // 戻るボタンで一覧に戻れる
      filesBody.querySelector<HTMLButtonElement>('[data-act="back"]')!.click();
      expect(filesBody.querySelector('button[data-path="bin.dat"]')).not.toBeNull();
    });
  });

  describe("4. file.changed による自動再読込と編集中保護", () => {
    it("編集していない開中ファイルは file.changed で自動的に file.read し直す", async () => {
      let readCount = 0;
      transport.request.mockImplementation(async (type) => {
        if (type === "file.list") {
          return { entries: [{ name: "app.ts", kind: "file" }] } satisfies FileListResponse;
        }
        if (type === "file.read") {
          readCount += 1;
          return readCount === 1
            ? ({ path: "app.ts", rev: "rev-1", content: "v1" } satisfies FileReadResponse)
            : ({ path: "app.ts", rev: "rev-2", content: "v2-from-ai" } satisfies FileReadResponse);
        }
        return {};
      });

      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();
      await ui.openFile("app.ts");
      expect(document.querySelector<HTMLTextAreaElement>(".ed-text")!.value).toBe("v1");

      transport.emit(
        makeEnvelope("file.changed", {
          sessionId: "sess-1",
          changes: [{ path: "app.ts", rev: "rev-2" }],
        }),
      );
      await flushMicrotasks();

      expect(readCount).toBe(2);
      expect(document.querySelector<HTMLTextAreaElement>(".ed-text")!.value).toBe("v2-from-ai");
      expect(document.querySelector<HTMLElement>(".fview-dirty")!.hidden).toBe(true);
    });

    it("編集中のファイルは file.changed が来ても上書きしない", async () => {
      let readCount = 0;
      transport.request.mockImplementation(async (type) => {
        if (type === "file.list") {
          return { entries: [{ name: "app.ts", kind: "file" }] } satisfies FileListResponse;
        }
        if (type === "file.read") {
          readCount += 1;
          return { path: "app.ts", rev: "rev-1", content: "v1" } satisfies FileReadResponse;
        }
        return {};
      });

      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();
      await ui.openFile("app.ts");

      const ta = document.querySelector<HTMLTextAreaElement>(".ed-text")!;
      ta.value = "my-local-edit";
      ta.dispatchEvent(new Event("input", { bubbles: true }));

      transport.emit(
        makeEnvelope("file.changed", {
          sessionId: "sess-1",
          changes: [{ path: "app.ts", rev: "rev-2" }],
        }),
      );
      await flushMicrotasks();

      expect(readCount).toBe(1);
      expect(ta.value).toBe("my-local-edit");
      expect(ui.hasDraft("sess-1", "app.ts")).toBe(true);
    });
  });

  describe("5. SCR-013 衝突確認の 3 択とスレッドへの 1 行記録", () => {
    function setupConflictScenario() {
      const conflictErr: ErrorBody = {
        code: "FILE_CONFLICT",
        message: "baseRev mismatch",
        details: {
          currentRev: "rev-2-server",
          currentContent: "server-latest-content",
        },
      };
      let saveCalls = 0;
      transport.request.mockImplementation(async (type, data) => {
        if (type === "file.list") {
          return { entries: [{ name: "conflict.ts", kind: "file" }] } satisfies FileListResponse;
        }
        if (type === "file.read") {
          return {
            path: "conflict.ts",
            rev: "rev-1",
            content: "initial-content",
          } satisfies FileReadResponse;
        }
        if (type === "file.save") {
          saveCalls += 1;
          const req = data as { baseRev: string };
          if (req.baseRev === "rev-1") {
            throw conflictErr;
          }
          return { rev: "rev-3-overwritten" };
        }
        return {};
      });
      return { getSaveCalls: () => saveCalls };
    }

    it("選択肢1「自分の編集で上書き」で currentRev を baseRev に再保存しスレッドに 1 行残す", async () => {
      setupConflictScenario();
      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();
      await ui.openFile("conflict.ts");

      const ta = document.querySelector<HTMLTextAreaElement>(".ed-text")!;
      ta.value = "my-edited-content";
      ta.dispatchEvent(new Event("input", { bubbles: true }));

      await ui.saveCurrentFile();

      const modal = document.getElementById("fileConflictModal")!;
      expect(modal.classList.contains("open")).toBe(true);
      expect(document.getElementById("fileConflictPath")!.textContent).toBe("conflict.ts");

      // 「自分の編集で上書き」を選択
      document.getElementById("fileConflictOverwrite")!.click();
      await flushMicrotasks();

      expect(modal.classList.contains("open")).toBe(false);
      expect(transport.request).toHaveBeenCalledWith("file.save", {
        sessionId: "sess-1",
        path: "conflict.ts",
        baseRev: "rev-2-server",
        content: "my-edited-content",
      });
      expect(ui.hasDraft("sess-1", "conflict.ts")).toBe(false);
      expect(ta.value).toBe("my-edited-content");

      const note = document.querySelector<HTMLElement>("#thread .file-conflict-note");
      expect(note).not.toBeNull();
      expect(note!.textContent).toBe(
        t("ja", "files.conflictResultOverwrite").replace("{path}", "conflict.ts"),
      );
    });

    it("選択肢2「最新を開き直す（未保存は捨てる）」で最新内容に置き換えスレッドに 1 行残す", async () => {
      setupConflictScenario();
      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();
      await ui.openFile("conflict.ts");

      const ta = document.querySelector<HTMLTextAreaElement>(".ed-text")!;
      ta.value = "my-edited-content";
      ta.dispatchEvent(new Event("input", { bubbles: true }));

      await ui.saveCurrentFile();
      expect(document.getElementById("fileConflictModal")!.classList.contains("open")).toBe(true);

      // 「最新を開き直す（未保存は捨てる）」を選択
      document.getElementById("fileConflictReload")!.click();
      await flushMicrotasks();

      expect(document.getElementById("fileConflictModal")!.classList.contains("open")).toBe(false);
      expect(ui.hasDraft("sess-1", "conflict.ts")).toBe(false);
      expect(document.querySelector<HTMLTextAreaElement>(".ed-text")!.value).toBe(
        "server-latest-content",
      );
      expect(document.querySelector<HTMLElement>(".fview-dirty")!.hidden).toBe(true);

      const note = document.querySelector<HTMLElement>("#thread .file-conflict-note");
      expect(note).not.toBeNull();
      expect(note!.textContent).toBe(
        t("ja", "files.conflictResultReload").replace("{path}", "conflict.ts"),
      );
    });

    it("選択肢3「キャンセル」（および ESC）で下書きを維持したまま閉じ、スレッドに 1 行残す", async () => {
      setupConflictScenario();
      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();
      await ui.openFile("conflict.ts");

      const ta = document.querySelector<HTMLTextAreaElement>(".ed-text")!;
      ta.value = "my-edited-content";
      ta.dispatchEvent(new Event("input", { bubbles: true }));

      await ui.saveCurrentFile();
      const modal = document.getElementById("fileConflictModal")!;
      expect(modal.classList.contains("open")).toBe(true);

      // 「キャンセル」を選択
      document.getElementById("fileConflictCancel")!.click();
      await flushMicrotasks();

      expect(modal.classList.contains("open")).toBe(false);
      expect(ui.hasDraft("sess-1", "conflict.ts")).toBe(true);
      expect(ta.value).toBe("my-edited-content");

      const note = document.querySelector<HTMLElement>("#thread .file-conflict-note");
      expect(note).not.toBeNull();
      expect(note!.textContent).toBe(
        t("ja", "files.conflictResultCancel").replace("{path}", "conflict.ts"),
      );

      // ESC でも同様にキャンセルできる
      await ui.saveCurrentFile();
      expect(modal.classList.contains("open")).toBe(true);
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      expect(modal.classList.contains("open")).toBe(false);
      expect(ui.hasDraft("sess-1", "conflict.ts")).toBe(true);
    });
  });

  describe("6. 会話のファイル名から右ペインに開く", () => {
    it("会話中の .diff-file を押すと右ペインを開いて該当ファイルをエディタで開く", async () => {
      transport.request.mockImplementation(async (type, data) => {
        if (type === "file.list") {
          return { entries: [{ name: "src", kind: "dir" }] } satisfies FileListResponse;
        }
        if (type === "file.read") {
          const req = data as { path: string };
          return {
            path: req.path,
            rev: "rev-login",
            content: "export function login() {}",
          } satisfies FileReadResponse;
        }
        return {};
      });

      const ui = setup({ filesOpen: false });
      ui.setSession("sess-1");
      await flushMicrotasks();

      expect(filesOpen).toBe(false);

      // 会話スレッド内のファイル編集ボタンをクリック
      const thread = document.getElementById("thread")!;
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "diff-file";
      btn.dataset.file = "src/pages/Login.tsx";
      btn.textContent = "src/pages/Login.tsx";
      thread.appendChild(btn);

      btn.click();
      await flushMicrotasks();

      expect(filesOpen).toBe(true);
      expect(document.body.classList.contains("files-open")).toBe(true);
      expect(ui.getOpenFilePath()).toBe("src/pages/Login.tsx");
      expect(document.querySelector<HTMLTextAreaElement>(".ed-text")!.value).toBe(
        "export function login() {}",
      );
    });
  });

  describe("7. エッジケース（競合レース・言語切替・スレッド再描画耐性・連続衝突・クライアント検査）", () => {
    it("自動再読込の file.read 応答待ち中に編集を始めた場合、遅れた応答で上書きしない", async () => {
      const reloadDeferred = deferred<FileReadResponse>();
      let readCount = 0;
      transport.request.mockImplementation((type) => {
        if (type === "file.list") {
          return Promise.resolve({
            entries: [{ name: "race.ts", kind: "file" }],
          } satisfies FileListResponse);
        }
        if (type === "file.read") {
          readCount += 1;
          if (readCount === 1) {
            return Promise.resolve({
              path: "race.ts",
              rev: "rev-1",
              content: "v1",
            } satisfies FileReadResponse);
          }
          return reloadDeferred.promise;
        }
        return Promise.resolve({});
      });

      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();
      await ui.openFile("race.ts");

      // file.changed が来て自動再読込が始まる
      transport.emit(
        makeEnvelope("file.changed", {
          sessionId: "sess-1",
          changes: [{ path: "race.ts", rev: "rev-2" }],
        }),
      );
      expect(readCount).toBe(2);

      // 応答前にユーザーが編集を始める
      const ta = document.querySelector<HTMLTextAreaElement>(".ed-text")!;
      ta.value = "user-typing-mid-flight";
      ta.dispatchEvent(new Event("input", { bubbles: true }));

      // 遅れて file.read が返っても上書きしない
      reloadDeferred.resolve({ path: "race.ts", rev: "rev-2", content: "v2-server" });
      await flushMicrotasks();

      expect(ta.value).toBe("user-typing-mid-flight");
      expect(ui.hasDraft("sess-1", "race.ts")).toBe(true);
    });

    it("chat.chunk の file_edit と file.changed で閉じたフォルダに .fdot とファイルに M が付く", async () => {
      transport.request.mockImplementation(async (type, data) => {
        if (type === "file.list") {
          const req = data as { path: string };
          if (req.path === "") {
            return {
              entries: [
                { name: "src", kind: "dir" },
                { name: "docs", kind: "dir" },
              ],
            } satisfies FileListResponse;
          }
          if (req.path === "docs") {
            return { entries: [{ name: "spec.md", kind: "file" }] } satisfies FileListResponse;
          }
        }
        return {};
      });

      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();

      const filesBody = document.getElementById("filesBody")!;
      expect(filesBody.querySelector('button[data-dir="src"] .fdot')).toBeNull();
      expect(filesBody.querySelector('button[data-dir="docs"] .fdot')).toBeNull();

      // chat.chunk で src/index.ts を編集
      transport.emit(
        makeEnvelope("chat.chunk", {
          sessionId: "sess-1",
          runId: "run-1",
          part: { kind: "file_edit", path: "src/index.ts", added: 3, removed: 1 },
        }),
      );
      expect(filesBody.querySelector('button[data-dir="src"] .fdot')).not.toBeNull();

      // file.changed で docs/spec.md が変更
      transport.emit(
        makeEnvelope("file.changed", {
          sessionId: "sess-1",
          changes: [{ path: "docs/spec.md", rev: "rev-spec" }],
        }),
      );
      expect(filesBody.querySelector('button[data-dir="docs"] .fdot')).not.toBeNull();

      // docs を開くと spec.md に M が付く
      filesBody.querySelector<HTMLButtonElement>('button[data-dir="docs"]')!.click();
      await flushMicrotasks();
      expect(filesBody.querySelector('button[data-path="docs/spec.md"] .fmark')?.textContent).toBe(
        "M",
      );
    });

    it("衝突解決の 1 行記録はスレッド再描画後も残り、言語切替で翻訳が更新され、モーダルは背景クリック・× で閉じてフォーカスを戻す", async () => {
      const conflictErr: ErrorBody = {
        code: "FILE_CONFLICT",
        message: "conflict",
        details: { currentRev: "rev-2", currentContent: "server" },
      };
      transport.request.mockImplementation(async (type) => {
        if (type === "file.list") {
          return { entries: [{ name: "note.ts", kind: "file" }] } satisfies FileListResponse;
        }
        if (type === "file.read") {
          return { path: "note.ts", rev: "rev-1", content: "local" } satisfies FileReadResponse;
        }
        if (type === "file.save") {
          throw conflictErr;
        }
        return {};
      });

      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();
      await ui.openFile("note.ts");

      const ta = document.querySelector<HTMLTextAreaElement>(".ed-text")!;
      ta.focus();
      ta.value = "local-edit";
      ta.dispatchEvent(new Event("input", { bubbles: true }));

      // 背景クリックでキャンセルし、フォーカスがエディタへ戻る
      await ui.saveCurrentFile();
      const modal = document.getElementById("fileConflictModal")!;
      expect(modal.classList.contains("open")).toBe(true);
      modal.dispatchEvent(new MouseEvent("click", { bubbles: true }));
      expect(modal.classList.contains("open")).toBe(false);
      expect(document.activeElement).toBe(ta);

      // × ボタンでも閉じる
      await ui.saveCurrentFile();
      document.getElementById("closeFileConflict")!.click();
      expect(modal.classList.contains("open")).toBe(false);

      // スレッドが履歴側で再描画されても 1 行記録が復元される
      const thread = document.getElementById("thread")!;
      const newInner = document.createElement("div");
      newInner.className = "thread-inner";
      thread.replaceChildren(newInner);
      await flushMicrotasks();

      const notes = thread.querySelectorAll<HTMLElement>(".file-conflict-note");
      expect(notes).toHaveLength(2);
      expect(notes[0].textContent).toBe(
        t("ja", "files.conflictResultCancel").replace("{path}", "note.ts"),
      );

      // 言語を en へ切り替えると文言が英語へ更新される
      lang = "en";
      ui.setLang("en");
      expect(notes[0].textContent).toBe(
        t("en", "files.conflictResultCancel").replace("{path}", "note.ts"),
      );
    });

    it("ワークツリー往復後も下書きの元 baseRev が保たれ、外部変更後に保存すると衝突確認が出る", async () => {
      const conflictErr: ErrorBody = {
        code: "FILE_CONFLICT",
        message: "conflict",
        details: { currentRev: "rev-remote-2", currentContent: "remote" },
      };
      transport.request.mockImplementation(async (type, data) => {
        if (type === "file.list") {
          return { entries: [{ name: "a.ts", kind: "file" }] } satisfies FileListResponse;
        }
        if (type === "file.read") {
          return { path: "a.ts", rev: "rev-1", content: "v1" } satisfies FileReadResponse;
        }
        if (type === "file.save") {
          const req = data as { baseRev: string };
          if (req.baseRev === "rev-1") throw conflictErr;
          return { rev: "rev-3" };
        }
        return {};
      });

      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();
      await ui.openFile("a.ts");

      const ta = document.querySelector<HTMLTextAreaElement>(".ed-text")!;
      ta.value = "v1-my-draft";
      ta.dispatchEvent(new Event("input", { bubbles: true }));

      // 別ワークツリーへ移ってから戻る
      ui.setSession("sess-2");
      await flushMicrotasks();
      ui.setSession("sess-1");
      await flushMicrotasks();
      await ui.openFile("a.ts");

      // 保存すると元の rev-1 が送られ、FILE_CONFLICT で SCR-013 が開く
      await ui.saveCurrentFile();
      expect(transport.request).toHaveBeenCalledWith("file.save", {
        sessionId: "sess-1",
        path: "a.ts",
        baseRev: "rev-1",
        content: "v1-my-draft",
      });
      expect(document.getElementById("fileConflictModal")!.classList.contains("open")).toBe(true);
    });

    it("上書き保存がさらに FILE_CONFLICT になった場合、最新の currentRev に更新して再試行できる", async () => {
      let attempt = 0;
      transport.request.mockImplementation(async (type) => {
        if (type === "file.list") {
          return { entries: [{ name: "c.ts", kind: "file" }] } satisfies FileListResponse;
        }
        if (type === "file.read") {
          return { path: "c.ts", rev: "rev-1", content: "v1" } satisfies FileReadResponse;
        }
        if (type === "file.save") {
          attempt += 1;
          if (attempt === 1) {
            throw {
              code: "FILE_CONFLICT",
              message: "conflict 1",
              details: { currentRev: "rev-2", currentContent: "v2" },
            } satisfies ErrorBody;
          }
          if (attempt === 2) {
            throw {
              code: "FILE_CONFLICT",
              message: "conflict 2",
              details: { currentRev: "rev-3", currentContent: "v3" },
            } satisfies ErrorBody;
          }
          return { rev: "rev-4" };
        }
        return {};
      });

      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();
      await ui.openFile("c.ts");

      const ta = document.querySelector<HTMLTextAreaElement>(".ed-text")!;
      ta.value = "my-v";
      ta.dispatchEvent(new Event("input", { bubbles: true }));

      await ui.saveCurrentFile();
      // 1 回目の上書き → 再度衝突、モーダルは開いたままエラー表示
      document.getElementById("fileConflictOverwrite")!.click();
      await flushMicrotasks();
      expect(document.getElementById("fileConflictModal")!.classList.contains("open")).toBe(true);
      expect(document.getElementById("fileConflictError")!.hidden).toBe(false);

      // 2 回目の上書き → rev-3 を使って成功
      document.getElementById("fileConflictOverwrite")!.click();
      await flushMicrotasks();
      expect(document.getElementById("fileConflictModal")!.classList.contains("open")).toBe(false);
      expect(transport.request).toHaveBeenLastCalledWith("file.save", {
        sessionId: "sess-1",
        path: "c.ts",
        baseRev: "rev-3",
        content: "my-v",
      });
    });

    it("NUL バイトを含む応答もクライアント側ガードで開かない", async () => {
      transport.request.mockImplementation(async (type) => {
        if (type === "file.list") {
          return { entries: [{ name: "raw.bin", kind: "file" }] } satisfies FileListResponse;
        }
        if (type === "file.read") {
          return { path: "raw.bin", rev: "rev-b", content: "abc\0def" } satisfies FileReadResponse;
        }
        return {};
      });

      const ui = setup();
      ui.setSession("sess-1");
      await flushMicrotasks();
      await ui.openFile("raw.bin");

      expect(document.querySelector(".ed-text")).toBeNull();
      expect(document.getElementById("filesBody")!.textContent).toContain(
        t("ja", "files.cannotOpen"),
      );
    });
  });
});
