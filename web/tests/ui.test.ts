import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import indexHtml from "../index.html?raw";
import mockHtml from "../../ui/mock/client.html?raw";
import type {
  ErrorBody,
  FileEntry,
  FileReadResponse,
  HistMessage,
  RepoInfo,
  WorktreeInfo,
} from "../src/protocol.gen";
import { setRunningSessions, t } from "../src/core";
import { initUi, isValidRepoUrl, type UiClient, type UiController } from "../src/layout";
import { FILES_PANE_HIDDEN } from "../src/layout/layout";

function loadBodyFromIndexHtml(): void {
  const match = indexHtml.match(/<body[^>]*>([\s\S]*?)<\/body>/i);
  const bodyHtml = (match ? match[1] : indexHtml).replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, "");
  document.body.innerHTML = bodyHtml;
  document.body.className = "";
  document.documentElement.removeAttribute("data-theme");
  document.documentElement.removeAttribute("style");
  document.documentElement.lang = "ja";
}

function deferred<T>() {
  let resolveFn!: (value: T) => void;
  let rejectFn!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolveFn = res;
    rejectFn = rej;
  });
  return { promise, resolve: resolveFn, reject: rejectFn };
}

describe("Web UI (#9)", () => {
  let ui: UiController | null = null;

  beforeEach(() => {
    localStorage.clear();
    sessionStorage.clear();
    Object.defineProperty(window, "innerWidth", {
      configurable: true,
      writable: true,
      value: 1440,
    });
    loadBodyFromIndexHtml();
  });

  afterEach(() => {
    ui?.destroy();
    ui = null;
    document.body.innerHTML = "";
    document.body.className = "";
  });

  describe("入力欄の高さ", () => {
    it("コードで value を変えたとき（送信後に空にするなど）も高さを合わせ直す", () => {
      ui = initUi({});
      const input = document.getElementById("input") as HTMLTextAreaElement;
      const scroll = vi.spyOn(input, "scrollHeight", "get").mockReturnValue(600);
      input.value = "長文\n".repeat(40);
      expect(input.style.height).toBe("200px");
      scroll.mockReturnValue(44);
      input.value = "";
      expect(input.value).toBe("");
      expect(input.style.height).toBe("44px");
    });
  });

  describe("1. 3ペインの幅変更・リセット・矢印キー", () => {
    it("サイドバーとファイルペインの幅をドラッグで変更し、ダブルクリック / Enter で既定値へ戻す", () => {
      ui = initUi({});

      const sidebar = document.getElementById("sidebar")!;
      const sidebarResizer = document.getElementById("sidebarResizer")!;
      const files = document.getElementById("files")!;
      const filesResizer = document.getElementById("filesResizer")!;

      // 初期値
      expect(document.documentElement.style.getPropertyValue("--sidebar-w")).toBe("264px");
      expect(document.documentElement.style.getPropertyValue("--files-w")).toBe("400px");

      // サイドバーをドラッグして 320px に変更（左端=48px、clientX=368 → 幅320px）
      vi.spyOn(sidebar, "getBoundingClientRect").mockReturnValue({
        left: 48, right: 312, top: 0, bottom: 800, width: 264, height: 800, x: 48, y: 0, toJSON: () => ({}),
      });
      sidebarResizer.dispatchEvent(new PointerEvent("pointerdown", { button: 0, pointerId: 1, clientX: 312, bubbles: true }));
      sidebarResizer.dispatchEvent(new PointerEvent("pointermove", { pointerId: 1, clientX: 368, bubbles: true }));
      sidebarResizer.dispatchEvent(new PointerEvent("pointerup", { pointerId: 1, clientX: 368, bubbles: true }));

      expect(document.documentElement.style.getPropertyValue("--sidebar-w")).toBe("320px");
      expect(sidebarResizer.getAttribute("aria-valuenow")).toBe("320");

      // ダブルクリックで既定値 (264px) へ戻る
      sidebarResizer.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
      expect(document.documentElement.style.getPropertyValue("--sidebar-w")).toBe("264px");
      expect(sidebarResizer.getAttribute("aria-valuenow")).toBe("264");

      // ファイルペインを開いてドラッグで 500px に変更（右端=1440px、clientX=940 → 幅500px）
      ui.setFilesOpen(true);
      vi.spyOn(files, "getBoundingClientRect").mockReturnValue({
        left: 1040, right: 1440, top: 0, bottom: 800, width: 400, height: 800, x: 1040, y: 0, toJSON: () => ({}),
      });
      filesResizer.dispatchEvent(new PointerEvent("pointerdown", { button: 0, pointerId: 2, clientX: 1040, bubbles: true }));
      filesResizer.dispatchEvent(new PointerEvent("pointermove", { pointerId: 2, clientX: 940, bubbles: true }));
      filesResizer.dispatchEvent(new PointerEvent("pointerup", { pointerId: 2, clientX: 940, bubbles: true }));

      expect(document.documentElement.style.getPropertyValue("--files-w")).toBe("500px");

      // Enter で既定値 (400px) へ戻る
      filesResizer.focus();
      filesResizer.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
      expect(document.documentElement.style.getPropertyValue("--files-w")).toBe("400px");
    });

    it("境目にフォーカスがあるとき矢印キーで ±16px 変わる", () => {
      ui = initUi({});

      const sidebarResizer = document.getElementById("sidebarResizer")!;
      const filesResizer = document.getElementById("filesResizer")!;

      // サイドバー（左側）：ArrowRight で +16、ArrowLeft で -16
      sidebarResizer.focus();
      const rightEv = new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true, cancelable: true });
      sidebarResizer.dispatchEvent(rightEv);
      expect(rightEv.defaultPrevented).toBe(true);
      expect(document.documentElement.style.getPropertyValue("--sidebar-w")).toBe("280px");

      sidebarResizer.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true, cancelable: true }));
      expect(document.documentElement.style.getPropertyValue("--sidebar-w")).toBe("264px");

      sidebarResizer.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true, cancelable: true }));
      expect(document.documentElement.style.getPropertyValue("--sidebar-w")).toBe("248px");

      // Enter で既定値に戻る
      sidebarResizer.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
      expect(document.documentElement.style.getPropertyValue("--sidebar-w")).toBe("264px");

      // ファイルペイン（右側）：ArrowLeft で +16、ArrowRight で -16
      filesResizer.focus();
      filesResizer.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true, cancelable: true }));
      expect(document.documentElement.style.getPropertyValue("--files-w")).toBe("416px");

      filesResizer.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true, cancelable: true }));
      expect(document.documentElement.style.getPropertyValue("--files-w")).toBe("400px");
    });
  });

  describe("2. Ctrl+B / Ctrl+E の開閉と preventDefault", () => {
    it("Ctrl+B でサイドバーを開閉し、ブラウザ既定動作を止める", () => {
      ui = initUi({});
      const railChat = document.getElementById("railChat")!;

      expect(document.body.classList.contains("nav-collapsed")).toBe(false);
      expect(railChat.getAttribute("aria-pressed")).toBe("true");

      const closeEv = new KeyboardEvent("keydown", { key: "b", ctrlKey: true, bubbles: true, cancelable: true });
      document.dispatchEvent(closeEv);
      expect(closeEv.defaultPrevented).toBe(true);
      expect(document.body.classList.contains("nav-collapsed")).toBe(true);
      expect(railChat.getAttribute("aria-pressed")).toBe("false");

      const openEv = new KeyboardEvent("keydown", { key: "B", ctrlKey: true, bubbles: true, cancelable: true });
      document.dispatchEvent(openEv);
      expect(openEv.defaultPrevented).toBe(true);
      expect(document.body.classList.contains("nav-collapsed")).toBe(false);
      expect(railChat.getAttribute("aria-pressed")).toBe("true");
    });

    it.runIf(FILES_PANE_HIDDEN)("ファイルペインを出さない間は Ctrl+E で開かず、ペインとレールも隠す", () => {
      ui = initUi({});
      expect(document.body.classList.contains("files-hidden")).toBe(true);

      const ev = new KeyboardEvent("keydown", { key: "e", ctrlKey: true, bubbles: true, cancelable: true });
      document.dispatchEvent(ev);
      expect(ev.defaultPrevented).toBe(false);
      expect(document.body.classList.contains("files-open")).toBe(false);

      ui.setFilesOpen(true);
      expect(document.body.classList.contains("files-open")).toBe(false);
    });

    it.skipIf(FILES_PANE_HIDDEN)("Ctrl+E でファイルペインを開閉し、ブラウザ既定動作を止める", () => {
      ui = initUi({});
      const railFiles = document.getElementById("railFiles")!;

      expect(document.body.classList.contains("files-open")).toBe(false);
      expect(railFiles.getAttribute("aria-pressed")).toBe("false");

      const openEv = new KeyboardEvent("keydown", { key: "e", ctrlKey: true, bubbles: true, cancelable: true });
      document.dispatchEvent(openEv);
      expect(openEv.defaultPrevented).toBe(true);
      expect(document.body.classList.contains("files-open")).toBe(true);
      expect(railFiles.getAttribute("aria-pressed")).toBe("true");

      const closeEv = new KeyboardEvent("keydown", { key: "e", ctrlKey: true, bubbles: true, cancelable: true });
      document.dispatchEvent(closeEv);
      expect(closeEv.defaultPrevented).toBe(true);
      expect(document.body.classList.contains("files-open")).toBe(false);
      expect(railFiles.getAttribute("aria-pressed")).toBe("false");
    });
  });

  describe("3. SCR-003 ワークツリー切替時に古い応答を捨てる", () => {
    it("切替前に開始した読み込みが遅れて届いても画面に反映しない", async () => {
      const firstLoad = deferred<HistMessage[]>();
      const secondLoad = deferred<HistMessage[]>();

      const loadThread = vi.fn((sessionId: string) => {
        if (sessionId === "sess-1") return firstLoad.promise;
        return secondLoad.promise;
      });

      const repos: RepoInfo[] = [
        { repoId: "r1", name: "remoru", defaultBranch: "main", harness: "pi", status: "ready" },
      ];
      const worktrees: Record<string, WorktreeInfo[]> = {
        r1: [
          { branch: "feat/one", isMain: false, sessionId: "sess-1" },
          { branch: "feat/two", isMain: false, sessionId: "sess-2" },
        ],
      };

      const client: UiClient = { loadThread };
      ui = initUi({ client });
      ui.setConnected(true);
      ui.setRepos(repos, worktrees);

      const wt1 = document.querySelector<HTMLButtonElement>('.worktree[data-session="sess-1"]')!;
      const wt2 = document.querySelector<HTMLButtonElement>('.worktree[data-session="sess-2"]')!;
      expect(wt1).toBeTruthy();
      expect(wt2).toBeTruthy();

      // 1つ目を選択 → 応答待ちの間に2つ目へ切替
      wt1.click();
      wt2.click();

      // 2つ目が先に返る
      secondLoad.resolve([
        {
          seq: 1, role: "user", kind: "chat", content: "SECOND_THREAD_MSG",
          harness: "pi", model: "opus", effort: null, status: "complete",
          exitCode: null, outputBytes: null, outputTruncated: null,
          createdAt: "2026-12-02T00:00:00Z", parts: null,
        },
      ]);
      await Promise.resolve();
      await Promise.resolve();

      const thread = document.getElementById("thread")!;
      expect(thread.textContent).toContain("SECOND_THREAD_MSG");

      // 遅れて1つ目の古い応答が届く → 捨てられること
      firstLoad.resolve([
        {
          seq: 1, role: "user", kind: "chat", content: "STALE_FIRST_MSG",
          harness: "pi", model: "opus", effort: null, status: "complete",
          exitCode: null, outputBytes: null, outputTruncated: null,
          createdAt: "2026-12-02T00:00:00Z", parts: null,
        },
      ]);
      await Promise.resolve();
      await Promise.resolve();

      expect(thread.textContent).toContain("SECOND_THREAD_MSG");
      expect(thread.textContent).not.toContain("STALE_FIRST_MSG");
    });
  });

  describe("4. SCR-008 / 009 / 010 モーダルの開閉とフォーカス復元", () => {
    it("SCR-008 リポジトリ登録モーダルが最初の入力欄へフォーカスし、ESC・背景クリック・× で閉じて元へフォーカスを戻す", () => {
      ui = initUi({});
      const addBtn = document.getElementById("addProject") as HTMLButtonElement;
      const modal = document.getElementById("repoAddModal")!;
      const urlInput = document.getElementById("repoUrlInput") as HTMLInputElement;
      const closeBtn = document.getElementById("closeRepoAdd") as HTMLButtonElement;

      // ESC で閉じて元のボタンへフォーカスが戻る
      addBtn.focus();
      addBtn.click();
      expect(modal.classList.contains("open")).toBe(true);
      expect(document.activeElement).toBe(urlInput);

      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      expect(modal.classList.contains("open")).toBe(false);
      expect(document.activeElement).toBe(addBtn);

      // 背景クリックで閉じて元のボタンへ戻る
      addBtn.focus();
      addBtn.click();
      expect(modal.classList.contains("open")).toBe(true);
      modal.dispatchEvent(new MouseEvent("click", { bubbles: true }));
      expect(modal.classList.contains("open")).toBe(false);
      expect(document.activeElement).toBe(addBtn);

      // × ボタンで閉じて元のボタンへ戻る
      addBtn.focus();
      addBtn.click();
      expect(modal.classList.contains("open")).toBe(true);
      closeBtn.click();
      expect(modal.classList.contains("open")).toBe(false);
      expect(document.activeElement).toBe(addBtn);
    });

    it("SCR-009 ワークツリー作成モーダルが最初の入力欄へフォーカスし、ESC・背景クリック・× で閉じて元へフォーカスを戻す", () => {
      ui = initUi({});
      ui.setRepos(
        [{ repoId: "r1", name: "remoru", defaultBranch: "main", harness: "pi", status: "ready" }],
        { r1: [{ branch: "main", isMain: true, sessionId: null }] },
      );

      const trigger = document.querySelector<HTMLButtonElement>('[data-add-tree="r1"]')!;
      const modal = document.getElementById("treeCreateModal")!;
      const branchInput = document.getElementById("treeBranchInput") as HTMLInputElement;
      const closeBtn = document.getElementById("closeTreeCreate") as HTMLButtonElement;

      // ESC
      trigger.focus();
      trigger.click();
      expect(modal.classList.contains("open")).toBe(true);
      expect(document.activeElement).toBe(branchInput);

      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      expect(modal.classList.contains("open")).toBe(false);
      expect(document.activeElement).toBe(trigger);

      // 背景クリック
      trigger.focus();
      trigger.click();
      modal.dispatchEvent(new MouseEvent("click", { bubbles: true }));
      expect(modal.classList.contains("open")).toBe(false);
      expect(document.activeElement).toBe(trigger);

      // ×
      trigger.focus();
      trigger.click();
      closeBtn.click();
      expect(modal.classList.contains("open")).toBe(false);
      expect(document.activeElement).toBe(trigger);
    });

    it("SCR-010 削除確認モーダルが ESC・背景クリック・× で閉じて元へフォーカスを戻す", () => {
      ui = initUi({});
      ui.setRepos(
        [{ repoId: "r1", name: "remoru", defaultBranch: "main", harness: "pi", status: "ready" }],
        { r1: [{ branch: "main", isMain: true, sessionId: null }] },
      );

      const trigger = document.querySelector<HTMLButtonElement>('[data-delete-repo="r1"]')!;
      const modal = document.getElementById("deleteConfirmModal")!;
      const closeBtn = document.getElementById("closeDeleteConfirm") as HTMLButtonElement;

      // ESC
      trigger.focus();
      trigger.click();
      expect(modal.classList.contains("open")).toBe(true);
      expect(modal.contains(document.activeElement)).toBe(true);

      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      expect(modal.classList.contains("open")).toBe(false);
      expect(document.activeElement).toBe(trigger);

      // 背景クリック
      trigger.focus();
      trigger.click();
      modal.dispatchEvent(new MouseEvent("click", { bubbles: true }));
      expect(modal.classList.contains("open")).toBe(false);
      expect(document.activeElement).toBe(trigger);

      // ×
      trigger.focus();
      trigger.click();
      closeBtn.click();
      expect(modal.classList.contains("open")).toBe(false);
      expect(document.activeElement).toBe(trigger);
    });
  });

  describe("5. SCR-009 SESSION_EXISTS で既存セッションを開くボタンを出す", () => {
    it("SESSION_EXISTS 応答で tree.exists と tree.openExisting を出し、押すと既存セッションを開く", async () => {
      const sessionExistsErr: ErrorBody = {
        code: "SESSION_EXISTS",
        message: "session already exists",
        details: { sessionId: "sess-existing-42" },
      };
      const createWorktree = vi.fn().mockRejectedValue(sessionExistsErr);
      const loadThread = vi.fn().mockResolvedValue([]);

      ui = initUi({ client: { createWorktree, loadThread } });
      ui.setConnected(true);
      ui.setRepos(
        [{ repoId: "r1", name: "remoru", defaultBranch: "main", harness: "pi", status: "ready" }],
        {
          r1: [
            { branch: "main", isMain: true, sessionId: null },
            { branch: "feat/dup", isMain: false, sessionId: "sess-existing-42" },
          ],
        },
      );

      ui.openTreeCreateModal("r1");
      const branchInput = document.getElementById("treeBranchInput") as HTMLInputElement;
      const form = document.getElementById("treeCreateForm") as HTMLFormElement;
      const openExistingBtn = document.getElementById("treeOpenExistingBtn") as HTMLButtonElement;
      const errBox = document.getElementById("treeCreateError")!;

      branchInput.value = "feat/dup";
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
      await Promise.resolve();
      await Promise.resolve();

      expect(createWorktree).toHaveBeenCalledWith({
        repoId: "r1",
        branch: "feat/dup",
        baseBranch: "main",
      });
      expect(errBox.textContent).toContain(t("ja", "tree.exists"));
      expect(openExistingBtn.hidden).toBe(false);
      expect(openExistingBtn.textContent).toBe(t("ja", "tree.openExisting"));

      // 「既存セッションを開く」を押すとモーダルが閉じて既存セッションを読み込む
      openExistingBtn.click();
      await Promise.resolve();
      expect(document.getElementById("treeCreateModal")!.classList.contains("open")).toBe(false);
      expect(loadThread).toHaveBeenCalledWith("sess-existing-42");
    });
  });

  describe("6. SCR-010 削除確認に対象名・消えるもの・「やめる」「削除する」がある", () => {
    it("リポジトリ削除確認で対象名と repo.deleteWarning を表示し、やめる・削除するがある", async () => {
      const deleteRepo = vi.fn().mockResolvedValue(undefined);
      ui = initUi({ client: { deleteRepo } });
      ui.setConnected(true);
      ui.setRepos(
        [{ repoId: "r1", name: "my-secret-repo", defaultBranch: "main", harness: "pi", status: "ready" }],
        { r1: [] },
      );

      ui.openDeleteConfirmModal({ kind: "repo", repoId: "r1", name: "my-secret-repo" });

      const modal = document.getElementById("deleteConfirmModal")!;
      const cancelBtn = document.getElementById("deleteConfirmCancel") as HTMLButtonElement;
      const submitBtn = document.getElementById("deleteConfirmSubmit") as HTMLButtonElement;
      const warning = document.getElementById("deleteConfirmWarning")!;

      expect(modal.classList.contains("open")).toBe(true);
      expect(modal.textContent).toContain("my-secret-repo");
      expect(warning.textContent).toBe(t("ja", "repo.deleteWarning").replace("{name}", "my-secret-repo"));
      expect(cancelBtn.textContent).toBe(t("ja", "common.stop"));
      expect(submitBtn.textContent).toBe(t("ja", "common.delete"));

      submitBtn.click();
      await Promise.resolve();
      expect(deleteRepo).toHaveBeenCalledWith({ repoId: "r1" });
      expect(modal.classList.contains("open")).toBe(false);
    });

    it("ワークツリー削除確認で対象名と tree.deleteWarning を表示する", async () => {
      const deleteWorktree = vi.fn().mockResolvedValue(undefined);
      ui = initUi({ client: { deleteWorktree } });
      ui.setConnected(true);

      ui.openDeleteConfirmModal({ kind: "worktree", sessionId: "sess-99", name: "feat/cleanup" });

      const modal = document.getElementById("deleteConfirmModal")!;
      const warning = document.getElementById("deleteConfirmWarning")!;
      const cancelBtn = document.getElementById("deleteConfirmCancel") as HTMLButtonElement;
      const submitBtn = document.getElementById("deleteConfirmSubmit") as HTMLButtonElement;

      expect(modal.textContent).toContain("feat/cleanup");
      expect(warning.textContent).toBe(t("ja", "tree.deleteWarning").replace("{name}", "feat/cleanup"));
      expect(cancelBtn.textContent).toBe(t("ja", "common.stop"));
      expect(submitBtn.textContent).toBe(t("ja", "common.delete"));

      submitBtn.click();
      await Promise.resolve();
      expect(deleteWorktree).toHaveBeenCalledWith({ sessionId: "sess-99" });
    });
  });

  describe("7. SCR-014 設定とスラッシュコマンド", () => {
    it("言語・テーマは localStorage(remoru.ui) から復元され、送信は Enter のみ", () => {
      localStorage.setItem(
        "remoru.ui",
        JSON.stringify({ lang: "en", fontSize: "small", theme: "dark" }),
      );
      ui = initUi({});

      expect(document.documentElement.lang).toBe("en");
      // 文字の大きさの設定は無くなった（古い保存値は読み捨てる）
      expect(document.documentElement.dataset.fs).toBeUndefined();
      expect("fontSize" in ui.getSettings()).toBe(false);
      expect(document.documentElement.dataset.theme).toBe("dark");
      expect("sendKey" in ui.getSettings()).toBe(false);

      // 送信は Enter のみ（修飾キー付きは改行）
      expect(ui.shouldSend(new KeyboardEvent("keydown", { key: "Enter" }))).toBe(true);
      expect(ui.shouldSend(new KeyboardEvent("keydown", { key: "Enter", ctrlKey: true }))).toBe(false);
      expect(ui.shouldSend(new KeyboardEvent("keydown", { key: "Enter", shiftKey: true }))).toBe(false);
    });

    it("未知の / は案内を返し通常文は null", () => {
      ui = initUi({});

      for (const cmd of ["/lang ja", "/theme", "/font small", "/help", "/forget-token", "/settings", "/send enter", "/nope"]) {
        const msg = ui.handleSlashCommand(cmd)!;
        expect(msg).toContain("不明なコマンド");
        expect(msg).toContain(cmd.split(" ")[0]);
      }
      // 設定は変わらない
      expect(ui.getSettings().lang).toBe("ja");
      expect(ui.getSettings().theme).toBe("system");
      expect(ui.handleSlashCommand("ふつうの文")).toBeNull();
    });

    it("`/` 入力中は /new・/resume を候補に出す", () => {
      ui = initUi({});

      expect(ui.getSlashSuggestions("/").map((s) => s.label)).toEqual(["/new", "/resume"]);
      expect(ui.getSlashSuggestions("/lang")).toEqual([]);
      expect(ui.getSlashSuggestions("")).toEqual([]);
    });

    it("ハーネス側コマンドが候補に出て、実行は素通し（null）になる", () => {
      ui = initUi({});
      ui.setHarnessSlashCommands([
        { name: "skill:foo", description: "foo のスキル", source: "skill" },
        { name: "fix-tests", description: "テストを直す", source: "prompt" },
        { name: "lang", description: "拡張の言語コマンド", source: "extension" },
      ]);

      const all = ui.getSlashSuggestions("/");
      expect(all.map((s) => s.label)).toEqual(["/new", "/resume", "/skill:foo", "/fix-tests", "/lang"]);
      expect(all.find((s) => s.label === "/skill:foo")).toMatchObject({
        insertText: "/skill:foo ",
        detail: "foo のスキル",
      });
      expect(ui.getSlashSuggestions("/skill").map((s) => s.label)).toEqual(["/skill:foo"]);
      expect(ui.getSlashSuggestions("/fix-tests x")).toEqual([]);
      expect(ui.getSlashSuggestions("ふつうの文")).toEqual([]);

      // ハーネス側はローカルで処理せず AI へ送る
      expect(ui.handleSlashCommand("/skill:foo やって")).toBeNull();
      expect(ui.handleSlashCommand("/fix-tests")).toBeNull();
      expect(ui.handleSlashCommand("/lang ja")).toBeNull();
      expect(ui.handleSlashCommand("/nope")).toContain("不明なコマンド");
    });

    it("SCR-014 設定：言語・テーマが即反映され localStorage(remoru.ui) に残る（送信キーは無い）", () => {
      ui = initUi({});
      document.getElementById("railSettings")!.click();
      expect(document.getElementById("settings")!.classList.contains("open")).toBe(true);
      expect(document.getElementById("pane-general")!.hidden).toBe(false);
      expect(document.getElementById("pane-providers")!.hidden).toBe(true);
      expect(document.getElementById("sendSwitch")).toBeNull();

      document.querySelector<HTMLButtonElement>('#langSwitch button[data-lang="en"]')!.click();
      expect(document.documentElement.lang).toBe("en");
      expect(document.getElementById("settingsTitle")!.textContent).toBe(t("en", "settings.title"));

      expect(document.getElementById("fontSizeSwitch")).toBeNull();
      document.querySelector<HTMLButtonElement>('#themeSwitch button[data-theme="dark"]')!.click();
      expect(document.documentElement.dataset.theme).toBe("dark");
      expect(
        document.querySelector('#themeSwitch button[data-theme="dark"]')!.getAttribute("aria-pressed"),
      ).toBe("true");

      expect(JSON.parse(localStorage.getItem("remoru.ui")!)).toMatchObject({
        lang: "en",
        theme: "dark",
      });
      // 送信は Enter のまま
      expect(ui.shouldSend(new KeyboardEvent("keydown", { key: "Enter" }))).toBe(true);
    });

    it("トークン削除ボタンで localStorage / sessionStorage の remoru.token を消す", () => {
      localStorage.setItem("remoru.token", "secret-tok");
      sessionStorage.setItem("remoru.token", "secret-tok");
      const onForgetToken = vi.fn();

      ui = initUi({ onForgetToken });
      ui.openSettingsModal();
      document.getElementById("forgetTokenBtn")!.click();

      expect(localStorage.getItem("remoru.token")).toBeNull();
      expect(sessionStorage.getItem("remoru.token")).toBeNull();
      expect(onForgetToken).toHaveBeenCalledTimes(1);
    });

    it("タブは矢印キーで移り、ESC で閉じるとレールの設定ボタンへ戻る", () => {
      ui = initUi({});
      const rail = document.getElementById("railSettings")!;
      ui.openSettingsModal(rail);
      const general = document.getElementById("tab-general")!;
      general.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }));
      expect(document.getElementById("tab-providers")!.getAttribute("aria-selected")).toBe("true");
      expect(document.getElementById("pane-providers")!.hidden).toBe(false);
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
      expect(document.getElementById("settings")!.classList.contains("open")).toBe(false);
      expect(document.activeElement).toBe(rail);
    });

  });

  describe("7b. SCR-008 リポジトリ登録（設定の後ろにあったケース）", () => {
    it("SCR-008 リポジトリ登録の URL 検証・重複検査・進捗・自動クローズ・失敗時リトライが動く", async () => {
      const addRepo = vi
        .fn()
        .mockRejectedValueOnce({
          code: "CLONE_FAILED",
          message: "clone failed",
          details: { reason: "permission denied" },
        })
        .mockResolvedValueOnce({ repoId: "r-new", status: "cloning" });

      ui = initUi({ client: { addRepo } });
      ui.setConnected(true);
      ui.setRepos(
        [{ repoId: "r1", name: "existing", defaultBranch: "main", harness: "pi", status: "ready" }],
        { r1: [] },
      );

      ui.openRepoAddModal();
      const modal = document.getElementById("repoAddModal")!;
      const urlInput = document.getElementById("repoUrlInput") as HTMLInputElement;
      const form = document.getElementById("repoAddForm") as HTMLFormElement;
      const errBox = document.getElementById("repoAddError")!;
      const progressBox = document.getElementById("repoAddProgress")!;
      const retryBtn = document.getElementById("repoAddRetryBtn") as HTMLButtonElement;

      // 不正な URL
      urlInput.value = "not a url";
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
      expect(errBox.textContent).toBe(t("ja", "repo.invalidUrl"));
      expect(addRepo).not.toHaveBeenCalled();

      // 重複リポジトリ
      urlInput.value = "https://github.com/org/existing.git";
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
      expect(errBox.textContent).toBe(t("ja", "repo.duplicate"));
      expect(addRepo).not.toHaveBeenCalled();

      // 失敗 → 理由とリトライボタン
      urlInput.value = "git@github.com:org/new-repo.git";
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
      await Promise.resolve();
      await Promise.resolve();
      expect(errBox.textContent).toContain(t("ja", "repo.cloneFailed"));
      expect(errBox.textContent).toContain("permission denied");
      expect(retryBtn.hidden).toBe(false);

      // リトライ → 進捗表示 → ready で自動クローズ
      retryBtn.click();
      await Promise.resolve();
      await Promise.resolve();
      ui.handleCloneProgress({ repoId: "r-new", phase: "receiving", receivedBytes: 1024, message: "50%" });
      expect(progressBox.textContent).toContain(t("ja", "repo.progressReceiving"));

      ui.handleRepoChanged([
        { repoId: "r1", name: "existing", defaultBranch: "main", harness: "pi", status: "ready" },
        { repoId: "r-new", name: "new-repo", defaultBranch: "main", harness: "pi", status: "ready" },
      ]);
      expect(modal.classList.contains("open")).toBe(false);
    });

    it("/forget-token も無く、不明なコマンドとして案内される", () => {
      ui = initUi({});
      expect(ui.handleSlashCommand("/forget-token")).toContain("不明なコマンド");
    });
  });

  describe("8. DOM 構造と CSS 変数が ui/mock/client.html と一致する", () => {
    it("主要 id / class が web/index.html に揃っている", () => {
      const requiredIds = [
        "railChat",
        "railRight",
        "railFiles",
        "sidebar",
        "addProject",
        "projects",
        "conn",
        "connText",
        "sidebarResizer",
        "thread",
        "composer",
        "input",
        "shellWhere",
        "effort",
        "effortBtn",
        "modelText",
        "effortText",
        "effortMenu",
        "send",
        "files",
        "filesTitle",
        "filesWhere",
        "filesBody",
        "filesResizer",
        "railSettings",
        "settings",
        "settingsTitle",
        "closeSettings",
        "pane-general",
        "pane-providers",
        "langSwitch",
        "themeSwitch",
      ];
      for (const id of requiredIds) {
        expect(document.getElementById(id), `missing #${id}`).not.toBeNull();
      }

      const requiredClasses = [
        ".rail",
        ".rail-tab",
        ".sidebar",
        ".brand",
        ".projects",
        ".sidebar-footer",
        ".conn",
        ".main",
        ".thread",
        ".composer",
        ".files",
        ".resizer",
        ".overlay",
        ".modal",
      ];
      for (const sel of requiredClasses) {
        expect(document.querySelector(sel), `missing ${sel}`).not.toBeNull();
      }

      // パネルの開閉は左右のレールに一本化する（パネル内の重複ボタンは置かない）
      expect(document.getElementById("collapseBtn")).toBeNull();
      expect(document.getElementById("filesClose")).toBeNull();
      // 設定ボタン自体が無い（設定はスラッシュコマンドで変える）
      expect(document.getElementById("openSettings")).toBeNull();
      // 右パネルの開閉ボタンは右端レールの中にある
      expect(document.getElementById("railRight")!.contains(document.getElementById("railFiles"))).toBe(true);
      expect(document.getElementById("railRight")!.contains(document.getElementById("railChat"))).toBe(false);

      // モックから外したもの（モバイルドロワー・拡張検索）が入っていないこと
      expect(document.getElementById("menuBtn")).toBeNull();
      expect(document.getElementById("scrim")).toBeNull();
      expect(document.getElementById("extSearch")).toBeNull();
    });

    it("主要 CSS 変数と文字の大きさ（18.5px）が style.css に定義されている", async () => {
      const fsMod = "node:fs";
      const urlMod = "node:url";
      const pathMod = "node:path";
      const { readFileSync } = (await import(/* @vite-ignore */ fsMod)) as {
        readFileSync: (path: string, encoding: "utf8") => string;
      };
      const { fileURLToPath } = (await import(/* @vite-ignore */ urlMod)) as {
        fileURLToPath: (u: string) => string;
      };
      const { resolve, dirname } = (await import(/* @vite-ignore */ pathMod)) as {
        resolve: (...p: string[]) => string;
        dirname: (p: string) => string;
      };
      const css = readFileSync(resolve(dirname(fileURLToPath(import.meta.url)), "../src/styles/style.css"), "utf8");

      const requiredVars = [
        "--bg",
        "--sidebar",
        "--panel",
        "--panel-2",
        "--code-bg",
        "--border",
        "--border-strong",
        "--text",
        "--text-2",
        "--text-3",
        "--accent",
        "--accent-hover",
        "--accent-text",
        "--accent-soft",
        "--accent-line",
        "--ok",
        "--add",
        "--del",
        "--shadow",
        "--radius",
        "--sidebar-w",
        "--files-w",
        "--sans",
        "--mono",
      ];
      for (const v of requiredVars) {
        expect(mockHtml).toContain(`${v}:`);
        expect(css, `missing CSS variable ${v}`).toContain(`${v}:`);
      }

      expect(css).toContain('data-theme="dark"');
      expect(css).toContain('data-theme="system"');
      expect(css).toContain("font: 18.5px/1.6 var(--sans)");
      expect(css).not.toContain("data-fs");
    });
  });

  describe("9. AI の出力とファイル内容を textContent で描く（XSS 防止）", () => {
    it("AI 出力に <script> や <img> が含まれても HTML 要素として解釈せず文字列として表示する", () => {
      ui = initUi({});

      const payload = '<script>window.__xss = true</script><img src=x onerror="window.__xss=1">';
      const messages: HistMessage[] = [
        {
          seq: 1,
          role: "assistant",
          kind: "chat",
          content: payload,
          harness: "pi",
          model: "opus",
          effort: "medium",
          status: "complete",
          exitCode: null,
          outputBytes: null,
          outputTruncated: null,
          createdAt: "2026-12-02T00:00:00Z",
          parts: [
            { kind: "text", text: payload },
            { kind: "tool", toolId: "t1", name: "bash", summary: payload, state: "done" },
            { kind: "file_edit", path: payload, added: 1, removed: 0 },
          ],
        },
      ];

      ui.renderThreadMessages(messages);

      const thread = document.getElementById("thread")!;
      expect(thread.querySelector("script")).toBeNull();
      expect(thread.querySelector("img")).toBeNull();
      expect(thread.textContent).toContain(payload);
    });

    it("ファイル内容に <script> や HTML タグが含まれても要素として解釈せず文字列として表示する", () => {
      ui = initUi({});

      const malicious = '<script>window.__fileXss = true</script><svg onload="alert(1)">';
      const file: FileReadResponse = {
        path: 'src/<img src=x onerror=alert(1)>.ts',
        rev: "abc123",
        content: malicious,
      };

      ui.renderFileContent(file);

      const filesBody = document.getElementById("filesBody")!;
      expect(filesBody.querySelector("script")).toBeNull();
      expect(filesBody.querySelector("img")).toBeNull();
      const editor = filesBody.querySelector<HTMLTextAreaElement>(".ed-text");
      expect(editor).not.toBeNull();
      expect(editor!.value).toBe(malicious);
      expect(filesBody.textContent).toContain(file.path);
    });

    it("シェルカード：exitCode 0 は .shell-status.ok、非 0 は err、出力は .shell-out に textContent で入る", () => {
      ui = initUi({});

      const shell = (seq: number, role: "user" | "assistant", content: string, exitCode: number | null): HistMessage => ({
        seq,
        role,
        kind: "shell",
        content,
        harness: null,
        model: null,
        effort: null,
        status: "complete",
        exitCode,
        outputBytes: null,
        outputTruncated: null,
        createdAt: "2026-12-02T00:00:00Z",
        parts: null,
      });
      const okOut = "hello\n<img src=x onerror=alert(1)>";
      const errOut = "ls: cannot access 'x': No such file or directory";
      ui.renderThreadMessages([
        shell(1, "user", "echo hello", null),
        shell(2, "assistant", okOut, 0),
        shell(3, "user", "ls x", null),
        shell(4, "assistant", errOut, 2),
      ]);

      const thread = document.getElementById("thread")!;
      const cards = Array.from(thread.querySelectorAll<HTMLElement>(".msg-shell"));
      expect(cards).toHaveLength(4);

      const okCard = thread.querySelector<HTMLElement>('.msg-shell[data-seq="2"]')!;
      const okStatus = okCard.querySelector<HTMLElement>(".shell-status")!;
      expect(okStatus.classList.contains("ok")).toBe(true);
      expect(okStatus.classList.contains("err")).toBe(false);
      expect(okCard.querySelector(".shell-out")!.textContent).toBe(okOut);
      expect(okCard.querySelector("img")).toBeNull();

      const errCard = thread.querySelector<HTMLElement>('.msg-shell[data-seq="4"]')!;
      const errStatus = errCard.querySelector<HTMLElement>(".shell-status")!;
      expect(errStatus.classList.contains("err")).toBe(true);
      expect(errStatus.classList.contains("ok")).toBe(false);
      expect(errCard.querySelector(".shell-out")!.textContent).toBe(errOut);

      const cmdCard = thread.querySelector<HTMLElement>('.msg-shell[data-seq="1"]')!;
      expect(cmdCard.querySelector(".cmd")!.textContent).toBe("echo hello");
      expect(cmdCard.querySelector(".shell-out")).toBeNull();
    });
  });

  describe("10. レビュー指摘修正の検証", () => {
    it("指摘1a: A のファイル表示後に B へ切替し、B 読み込み中に言語変更を挟んでも A の内容が再描画されない", async () => {
      const loadA = deferred<HistMessage[]>();
      const loadB = deferred<HistMessage[]>();
      const listA = deferred<FileEntry[]>();
      const listB = deferred<FileEntry[]>();
      const readA = deferred<FileReadResponse>();

      const client: UiClient = {
        loadThread: vi.fn((sid: string) => (sid === "sess-a" ? loadA.promise : loadB.promise)),
        listFiles: vi.fn((sid: string) => (sid === "sess-a" ? listA.promise : listB.promise)),
        readFile: vi.fn(() => readA.promise),
      };

      ui = initUi({ client });
      ui.setConnected(true);
      ui.setRepos(
        [{ repoId: "r1", name: "remoru", defaultBranch: "main", harness: "pi", status: "ready" }],
        {
          r1: [
            { branch: "feat/a", isMain: false, sessionId: "sess-a" },
            { branch: "feat/b", isMain: false, sessionId: "sess-b" },
          ],
        },
      );

      // A を選択してスレッド・ファイル一覧・ファイル内容を表示
      const selA = ui.selectWorktree("r1", "feat/a", "sess-a");
      loadA.resolve([
        {
          seq: 1, role: "user", kind: "chat", content: "THREAD_FROM_A",
          harness: "pi", model: "opus", effort: null, status: "complete",
          exitCode: null, outputBytes: null, outputTruncated: null,
          createdAt: "2026-12-02T00:00:00Z", parts: null,
        },
      ]);
      listA.resolve([{ name: "only-in-a.ts", kind: "file" }]);
      await selA;

      const fileBtnA = document.querySelector<HTMLButtonElement>('#filesBody button[data-path="only-in-a.ts"]')!;
      expect(fileBtnA).toBeTruthy();
      fileBtnA.click();
      readA.resolve({ path: "only-in-a.ts", rev: "rev-a", content: "CONTENT_FROM_A" });
      await Promise.resolve();
      await Promise.resolve();

      const filesBody = document.getElementById("filesBody")!;
      const thread = document.getElementById("thread")!;
      expect(filesBody.textContent).toContain("only-in-a.ts");
      expect(filesBody.querySelector<HTMLTextAreaElement>(".ed-text")?.value).toBe("CONTENT_FROM_A");

      // B へ切替（loadB / listB はまだ未完了）
      const selB = ui.selectWorktree("r1", "feat/b", "sess-b");

      // 切替直後に A のファイル表示がクリアされていること
      expect(filesBody.textContent).not.toContain("only-in-a.ts");
      expect(filesBody.querySelector(".ed-text")).toBeNull();

      // B の読み込み中に言語を en へ変更
      ui.setSettings({ lang: "en" });

      // A のファイル・ファイル一覧・スレッドが再描画されないこと
      expect(filesBody.textContent).not.toContain("only-in-a.ts");
      expect(filesBody.querySelector(".ed-text")).toBeNull();
      expect(thread.textContent).not.toContain("THREAD_FROM_A");
      expect(thread.textContent).toContain(t("en", "hist.loading"));

      // B の読み込み完了後は B の内容が表示されること
      loadB.resolve([]);
      listB.resolve([{ name: "only-in-b.ts", kind: "file" }]);
      await selB;
      expect(filesBody.textContent).toContain("only-in-b.ts");
      expect(filesBody.textContent).not.toContain("only-in-a.ts");
    });

    it("指摘1b: A のファイル表示後にセッションなしの B へ切り替えた後、言語変更しても A が復活しない", async () => {
      const client: UiClient = {
        loadThread: vi.fn().mockResolvedValue([
          {
            seq: 1, role: "user", kind: "chat", content: "THREAD_FROM_A",
            harness: "pi", model: "opus", effort: null, status: "complete",
            exitCode: null, outputBytes: null, outputTruncated: null,
            createdAt: "2026-12-02T00:00:00Z", parts: null,
          },
        ]),
        listFiles: vi.fn().mockResolvedValue([{ name: "only-in-a.ts", kind: "file" }]),
        readFile: vi.fn().mockResolvedValue({
          path: "only-in-a.ts",
          rev: "rev-a",
          content: "CONTENT_FROM_A",
        }),
      };

      ui = initUi({ client });
      ui.setConnected(true);
      ui.setRepos(
        [{ repoId: "r1", name: "remoru", defaultBranch: "main", harness: "pi", status: "ready" }],
        {
          r1: [
            { branch: "main", isMain: true, sessionId: null },
            { branch: "feat/a", isMain: false, sessionId: "sess-a" },
          ],
        },
      );

      await ui.selectWorktree("r1", "feat/a", "sess-a");
      document.querySelector<HTMLButtonElement>('#filesBody button[data-path="only-in-a.ts"]')!.click();
      await Promise.resolve();
      await Promise.resolve();

      const filesBody = document.getElementById("filesBody")!;
      expect(filesBody.querySelector<HTMLTextAreaElement>(".ed-text")?.value).toBe("CONTENT_FROM_A");

      // セッションなしの main へ切替
      await ui.selectWorktree("r1", "main", null);
      expect(filesBody.childElementCount).toBe(0);

      // 言語変更しても A のファイルや一覧が復活しないこと
      ui.setSettings({ lang: "en" });
      expect(filesBody.childElementCount).toBe(0);
      expect(filesBody.textContent).not.toContain("only-in-a.ts");
      expect(filesBody.querySelector(".ed-text")).toBeNull();
      expect(document.getElementById("thread")!.textContent).toContain(t("en", "chat.empty"));
    });

    it("指摘2a: tree.create 応答待ち中に ESC で閉じて別リポジトリ作成画面を開いても、古い成功応答が新しいモーダルや新 repoId を操作しない", async () => {
      const createR1 = deferred<{ sessionId: string }>();
      const createWorktree = vi.fn(() => createR1.promise);
      const listWorktrees = vi.fn().mockResolvedValue([]);
      const loadThread = vi.fn().mockResolvedValue([]);

      ui = initUi({ client: { createWorktree, listWorktrees, loadThread } });
      ui.setConnected(true);
      ui.setRepos(
        [
          { repoId: "r1", name: "repo-one", defaultBranch: "main", harness: "pi", status: "ready" },
          { repoId: "r2", name: "repo-two", defaultBranch: "develop", harness: "pi", status: "ready" },
        ],
        {
          r1: [{ branch: "main", isMain: true, sessionId: null }],
          r2: [{ branch: "develop", isMain: true, sessionId: null }],
        },
      );

      const modal = document.getElementById("treeCreateModal")!;
      const branchInput = document.getElementById("treeBranchInput") as HTMLInputElement;
      const form = document.getElementById("treeCreateForm") as HTMLFormElement;

      // r1 で作成送信（応答待ち）
      ui.openTreeCreateModal("r1");
      branchInput.value = "feat/r1-branch";
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
      expect(createWorktree).toHaveBeenCalledWith({
        repoId: "r1",
        branch: "feat/r1-branch",
        baseBranch: "main",
      });

      // ESC で閉じ、r2 の作成画面を開く
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      expect(modal.classList.contains("open")).toBe(false);

      ui.openTreeCreateModal("r2");
      expect(modal.classList.contains("open")).toBe(true);
      branchInput.value = "feat/r2-draft";

      // 古い r1 の応答が成功で返る
      createR1.resolve({ sessionId: "sess-r1-new" });
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();

      // r2 のモーダルは閉じられず、入力も維持され、r2 に古い結果が結び付かないこと
      expect(modal.classList.contains("open")).toBe(true);
      expect(branchInput.value).toBe("feat/r2-draft");
      expect(listWorktrees).not.toHaveBeenCalledWith("r2");
      expect(loadThread).not.toHaveBeenCalledWith("sess-r1-new");
    });

    it("指摘2b: tree.create 応答待ち中に ESC で閉じて別リポジトリ作成画面を開いても、古い失敗応答が別世代の画面を操作しない", async () => {
      const createR1 = deferred<{ sessionId: string }>();
      const createR2 = deferred<{ sessionId: string }>();
      let callCount = 0;
      const createWorktree = vi.fn(() => {
        callCount += 1;
        return callCount === 1 ? createR1.promise : createR2.promise;
      });

      ui = initUi({ client: { createWorktree } });
      ui.setConnected(true);
      ui.setRepos(
        [
          { repoId: "r1", name: "repo-one", defaultBranch: "main", harness: "pi", status: "ready" },
          { repoId: "r2", name: "repo-two", defaultBranch: "develop", harness: "pi", status: "ready" },
        ],
        {
          r1: [{ branch: "main", isMain: true, sessionId: null }],
          r2: [{ branch: "develop", isMain: true, sessionId: null }],
        },
      );

      const modal = document.getElementById("treeCreateModal")!;
      const branchInput = document.getElementById("treeBranchInput") as HTMLInputElement;
      const form = document.getElementById("treeCreateForm") as HTMLFormElement;
      const errBox = document.getElementById("treeCreateError")!;
      const openExistingBtn = document.getElementById("treeOpenExistingBtn") as HTMLButtonElement;
      const submitBtn = document.getElementById("treeCreateSubmitBtn") as HTMLButtonElement;

      // r1 で送信 → ESC で閉じる → r2 を開いて r2 も送信中状態にする
      ui.openTreeCreateModal("r1");
      branchInput.value = "feat/r1-dup";
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));

      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      ui.openTreeCreateModal("r2");
      branchInput.value = "feat/r2-new";
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
      expect(submitBtn.disabled).toBe(true);

      // 古い r1 が SESSION_EXISTS で失敗する
      createR1.reject({
        code: "SESSION_EXISTS",
        message: "session already exists",
        details: { sessionId: "sess-r1-existing" },
      } satisfies ErrorBody);
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();

      // r2 の画面にエラーや既存ボタンが出ず、r2 の送信中状態も壊されないこと
      expect(modal.classList.contains("open")).toBe(true);
      expect(errBox.hidden).toBe(true);
      expect(errBox.textContent).toBe("");
      expect(openExistingBtn.hidden).toBe(true);
      expect(submitBtn.disabled).toBe(true);
    });

    it("指摘3a: モーダル表示中に handleRepoChanged() でサイドバーが再描画されても、閉じたとき再描画後の対応ボタンへフォーカスが戻る", () => {
      ui = initUi({});
      const initialRepos: RepoInfo[] = [
        { repoId: "r1", name: "remoru", defaultBranch: "main", harness: "pi", status: "ready" },
      ];
      ui.setRepos(initialRepos, { r1: [{ branch: "main", isMain: true, sessionId: null }] });

      const oldTrigger = document.querySelector<HTMLButtonElement>('[data-add-tree="r1"]')!;
      const modal = document.getElementById("treeCreateModal")!;
      oldTrigger.focus();
      oldTrigger.click();
      expect(modal.classList.contains("open")).toBe(true);

      // モーダルを開いている間にサイドバーを再描画する
      ui.handleRepoChanged([
        { repoId: "r1", name: "remoru", defaultBranch: "main", harness: "pi", status: "ready" },
        { repoId: "r2", name: "other", defaultBranch: "main", harness: "pi", status: "ready" },
      ]);
      expect(oldTrigger.isConnected).toBe(false);

      // ESC で閉じると再描画後の対応ボタンへフォーカスが戻ること
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      expect(modal.classList.contains("open")).toBe(false);

      const newTrigger = document.querySelector<HTMLButtonElement>('[data-add-tree="r1"]')!;
      expect(newTrigger).toBeTruthy();
      expect(newTrigger).not.toBe(oldTrigger);
      expect(document.activeElement).toBe(newTrigger);
    });

    it("指摘3b: モーダル表示中に開いた元の対象がサイドバーから消えた場合、閉じたとき安定した代替ボタンへフォーカスが戻る", () => {
      ui = initUi({});
      ui.setRepos(
        [{ repoId: "r1", name: "remoru", defaultBranch: "main", harness: "pi", status: "ready" }],
        { r1: [{ branch: "main", isMain: true, sessionId: null }] },
      );

      const oldTrigger = document.querySelector<HTMLButtonElement>('[data-delete-repo="r1"]')!;
      const modal = document.getElementById("deleteConfirmModal")!;
      oldTrigger.focus();
      oldTrigger.click();
      expect(modal.classList.contains("open")).toBe(true);

      // r1 が消える
      ui.handleRepoChanged([]);
      expect(oldTrigger.isConnected).toBe(false);

      // ESC で閉じると安定した代替ボタン（#addProject）へフォーカスが戻ること
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      expect(modal.classList.contains("open")).toBe(false);
      expect(document.activeElement).toBe(document.getElementById("addProject"));
    });

    it("指摘4: style.css の --sans / --mono が ui/mock/client.html の :root と一致し、web/index.html に外部フォント読み込みが無い", async () => {
      const fsMod = "node:fs";
      const urlMod = "node:url";
      const pathMod = "node:path";
      const { readFileSync } = (await import(/* @vite-ignore */ fsMod)) as {
        readFileSync: (path: string, encoding: "utf8") => string;
      };
      const { fileURLToPath } = (await import(/* @vite-ignore */ urlMod)) as {
        fileURLToPath: (u: string) => string;
      };
      const { resolve, dirname } = (await import(/* @vite-ignore */ pathMod)) as {
        resolve: (...p: string[]) => string;
        dirname: (p: string) => string;
      };
      const css = readFileSync(resolve(dirname(fileURLToPath(import.meta.url)), "../src/styles/style.css"), "utf8");

      const mockSans = mockHtml.match(/--sans:\s*([^;]+);/)?.[1]?.trim();
      const mockMono = mockHtml.match(/--mono:\s*([^;]+);/)?.[1]?.trim();
      const cssSans = css.match(/--sans:\s*([^;]+);/)?.[1]?.trim();
      const cssMono = css.match(/--mono:\s*([^;]+);/)?.[1]?.trim();

      expect(mockSans).toBeTruthy();
      expect(mockMono).toBeTruthy();
      expect(cssSans).toBe(mockSans);
      expect(cssMono).toBe(mockMono);

      expect(indexHtml).not.toContain("fonts.googleapis.com");
      expect(indexHtml).not.toContain("fonts.gstatic.com");
    });

    it("指摘5: 言語選択ボタンの文言は HTML に直書きされず applyI18n() で辞書キーから設定される", () => {
      const jaBtnBefore = document.querySelector<HTMLButtonElement>('#langSwitch button[data-lang="ja"]')!;
      const enBtnBefore = document.querySelector<HTMLButtonElement>('#langSwitch button[data-lang="en"]')!;

      // initUi() 呼び出し前の素の index.html には直書き文言が無いこと
      expect(jaBtnBefore.textContent?.trim()).toBe("");
      expect(enBtnBefore.textContent?.trim()).toBe("");

      ui = initUi({});

      expect(jaBtnBefore.textContent).toBe(t("ja", "settings.languageJa"));
      expect(enBtnBefore.textContent).toBe(t("ja", "settings.languageEn"));

      // 英語へ切り替えても辞書キーから設定されること
      enBtnBefore.click();
      expect(jaBtnBefore.textContent).toBe(t("en", "settings.languageJa"));
      expect(enBtnBefore.textContent).toBe(t("en", "settings.languageEn"));
    });
  });

  describe("リポジトリ登録の URL と切断中の扱い", () => {
    it("ホストと同じく https:// ・ ssh:// ・ scp 形式だけを通す", () => {
      for (const ok of [
        "https://github.com/org/repo.git",
        "ssh://git@github.com/org/repo.git",
        "git@github.com:org/repo.git",
      ]) {
        expect(isValidRepoUrl(ok), ok).toBe(true);
      }
      for (const ng of [
        "http://example.com/org/repo.git",
        "git://example.com/org/repo.git",
        "file:///home/user/repo",
        "file://localhost/home/user/repo",
        "/home/user/repo",
        "ext::sh -c touch% /tmp/x",
        "-uhttps://x/y",
        "https:///repo",
        "git@-oProxy:org/repo",
        "github.com:org/repo",
      ]) {
        expect(isValidRepoUrl(ng), ng).toBe(false);
      }
    });

    it("切断中は登録を送らず、clone の失敗ではなく未接続と出す", () => {
      const addRepo = vi.fn();
      ui = initUi({ client: { addRepo } });
      ui.openRepoAddModal();
      const urlInput = document.getElementById("repoUrlInput") as HTMLInputElement;
      const form = document.getElementById("repoAddForm") as HTMLFormElement;
      const errBox = document.getElementById("repoAddError")!;
      const retryBtn = document.getElementById("repoAddRetryBtn") as HTMLButtonElement;

      urlInput.value = "https://github.com/org/new.git";
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
      expect(addRepo).not.toHaveBeenCalled();
      expect(errBox.hidden).toBe(false);
      expect(errBox.textContent).toBe(t("ja", "error.offline"));
      expect(retryBtn.hidden).toBe(true);
    });

    it("ホストの応答が来ないまま失敗したときも clone の失敗とは言わない", async () => {
      const addRepo = vi.fn().mockRejectedValue(new Error("timeout"));
      ui = initUi({ client: { addRepo } });
      ui.setConnected(true);
      ui.openRepoAddModal();
      const urlInput = document.getElementById("repoUrlInput") as HTMLInputElement;
      const form = document.getElementById("repoAddForm") as HTMLFormElement;
      const errBox = document.getElementById("repoAddError")!;

      urlInput.value = "https://github.com/org/new.git";
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
      await vi.waitFor(() => expect(errBox.hidden).toBe(false));
      expect(errBox.textContent).toBe(t("ja", "error.unknown"));
    });
  });

  describe("ワークツリー一覧の再取得", () => {
    afterEach(() => {
      setRunningSessions(new Set());
    });

    it("リポジトリを閉じて開き直すと tree.list を取り直して外で作られたワークツリーを表示する", async () => {
      let call = 0;
      const listWorktrees = vi.fn(async (): Promise<WorktreeInfo[]> => {
        call++;
        return call === 1
          ? [{ branch: "main", isMain: true, sessionId: "s-main" }]
          : [
              { branch: "main", isMain: true, sessionId: "s-main" },
              { branch: "feat/ai", isMain: false, sessionId: "s-ai" },
            ];
      });
      ui = initUi({ client: { listWorktrees } });
      ui.setConnected(true);
      ui.setRepos([{ repoId: "r1", name: "remoru", defaultBranch: "main", harness: "pi", status: "ready" }]);

      const toggle = () => document.querySelector<HTMLButtonElement>('[data-toggle="r1"]')!;
      toggle().click();
      await vi.waitFor(() => expect(listWorktrees).toHaveBeenCalledTimes(1));
      expect(document.querySelectorAll(".worktree")).toHaveLength(1);

      // 閉じて開き直す
      toggle().click();
      toggle().click();
      await vi.waitFor(() => expect(listWorktrees).toHaveBeenCalledTimes(2));
      expect(document.querySelectorAll(".worktree")).toHaveLength(2);
      expect(document.querySelector('[data-branch="feat/ai"]')).toBeTruthy();
    });

    it("AI 実行が終わると開いているリポジトリのワークツリー一覧を取り直す", async () => {
      const listWorktrees = vi.fn(async (): Promise<WorktreeInfo[]> => [
        { branch: "main", isMain: true, sessionId: "s-main" },
        { branch: "feat/by-ai", isMain: false, sessionId: "s-ai" },
      ]);
      ui = initUi({ client: { listWorktrees } });
      ui.setConnected(true);
      ui.setRepos(
        [{ repoId: "r1", name: "remoru", defaultBranch: "main", harness: "pi", status: "ready" }],
        { r1: [{ branch: "main", isMain: true, sessionId: "s-main" }] },
      );

      setRunningSessions(new Set(["s-main"]));
      expect(listWorktrees).not.toHaveBeenCalled();

      setRunningSessions(new Set());
      await vi.waitFor(() => expect(listWorktrees).toHaveBeenCalledWith("r1"));
      expect(document.querySelector('[data-branch="feat/by-ai"]')).toBeTruthy();
    });

    it("閉じているリポジトリでワークツリーを作成するとツリーを開いて表示する", async () => {
      const createWorktree = vi.fn(async () => ({ branch: "feat/new", isMain: false, sessionId: "s-new" }));
      const listWorktrees = vi.fn(async (): Promise<WorktreeInfo[]> => [
        { branch: "main", isMain: true, sessionId: "s-main" },
        { branch: "feat/new", isMain: false, sessionId: "s-new" },
      ]);
      ui = initUi({ client: { createWorktree, listWorktrees } });
      ui.setConnected(true);
      ui.setRepos([{ repoId: "r1", name: "remoru", defaultBranch: "main", harness: "pi", status: "ready" }]);

      // 閉じた状態から + で作成
      document.querySelector<HTMLButtonElement>('[data-add-tree="r1"]')!.click();
      const branchInput = document.getElementById("treeBranchInput") as HTMLInputElement;
      const form = document.getElementById("treeCreateForm") as HTMLFormElement;
      branchInput.value = "feat/new";
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));

      await vi.waitFor(() => expect(listWorktrees).toHaveBeenCalledWith("r1"));
      const group = document.querySelector(".tree-group")!;
      expect(group.classList.contains("open")).toBe(true);
      expect(document.querySelector('[data-branch="feat/new"]')).toBeTruthy();
    });
  });
});
