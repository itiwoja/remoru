import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import indexHtml from "../index.html?raw";
import type { IssueGetResponse, IssueListResponse, IssueSummary, RepoInfo } from "../src/protocol.gen";
import { t } from "../src/core";
import { initUi, type UiClient, type UiController } from "../src/layout";
import { isSafeIssueUrl } from "../src/layout/issue-modal";

function loadBody(): void {
  const match = indexHtml.match(/<body[^>]*>([\s\S]*?)<\/body>/i);
  document.body.innerHTML = (match ? match[1] : indexHtml).replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, "");
  document.documentElement.lang = "ja";
}

async function flush(): Promise<void> {
  for (let i = 0; i < 5; i++) await Promise.resolve();
}

const repo: RepoInfo = { repoId: "r1", name: "remoru", defaultBranch: "main", harness: "pi", status: "ready" };

function issue(number: number, extra: Partial<IssueSummary> = {}): IssueSummary {
  return {
    number,
    title: `Issue ${number}`,
    state: "open",
    author: "octo",
    labels: [],
    comments: 0,
    createdAt: "2026-12-01T00:00:00Z",
    updatedAt: "2026-12-02T00:00:00Z",
    url: `https://github.com/o/r/issues/${number}`,
    ...extra,
  };
}

const $ = <T extends HTMLElement = HTMLElement>(id: string): T => document.getElementById(id) as T;
const rows = (): HTMLElement[] => [...document.querySelectorAll<HTMLElement>(".issue-row")];

describe("SCR-018 Issue", () => {
  let ui: UiController | null = null;

  beforeEach(() => {
    localStorage.clear();
    loadBody();
  });

  afterEach(() => {
    ui?.destroy();
    ui = null;
    document.body.innerHTML = "";
  });

  function mount(client: UiClient, repos: RepoInfo[] = [repo]): void {
    ui = initUi({ client });
    ui.setConnected(true);
    ui.setRepos(repos);
  }

  it("clone 済みのリポジトリの行にだけボタンを出し、押すと Open の 1 ページ目を読む", async () => {
    const listIssues = vi.fn().mockResolvedValue({
      issues: [issue(3, { comments: 2, labels: [{ name: "bug", color: "d73a4a" }, { name: "x", color: "red;" }] })],
      hasMore: true,
    } satisfies IssueListResponse);
    mount({ listIssues }, [repo, { ...repo, repoId: "r2", name: "wip", status: "cloning" }]);

    const btns = [...document.querySelectorAll<HTMLButtonElement>("[data-issues]")];
    expect(btns.map((b) => b.dataset.issues)).toEqual(["r1"]);
    btns[0].click();
    expect($("issueModal").classList.contains("open")).toBe(true);
    expect($("issueTitle").textContent).toBe("remoru の Issue");
    expect($("issueListStatus").textContent).toBe(t("ja", "issue.loading"));
    await flush();

    expect(listIssues).toHaveBeenCalledWith({ repoId: "r1", state: "open", page: 1 });
    expect($("issueListStatus").hidden).toBe(true);
    const [row] = rows();
    expect(row.querySelector(".issue-row-title")!.textContent).toBe("#3Issue 3");
    expect(row.querySelector(".issue-comments")!.textContent).toBe("2");
    const dots = [...row.querySelectorAll<HTMLElement>(".issue-label-dot")];
    expect(dots[0].style.background).not.toBe("");
    // 不正な色は使わない
    expect(dots[1].style.background).toBe("");
    expect($("issueMoreBtn").hidden).toBe(false);

    // 続きのページは重なった分を落として足す
    listIssues.mockResolvedValueOnce({ issues: [issue(3), issue(2)], hasMore: false });
    $("issueMoreBtn").click();
    await flush();
    expect(listIssues).toHaveBeenLastCalledWith({ repoId: "r1", state: "open", page: 2 });
    expect(rows().map((r) => r.dataset.number)).toEqual(["3", "2"]);
    expect($("issueMoreBtn").hidden).toBe(true);
  });

  it("Closed に切り替えると読み直し、古い応答は捨てる。空なら案内を出す", async () => {
    let resolveOpen!: (v: IssueListResponse) => void;
    const listIssues = vi
      .fn()
      .mockReturnValueOnce(new Promise<IssueListResponse>((r) => (resolveOpen = r)))
      .mockResolvedValueOnce({ issues: [], hasMore: false });
    mount({ listIssues });
    ui!.openIssueModal("r1");
    $("issueStateClosed").click();
    expect($("issueStateClosed").getAttribute("aria-pressed")).toBe("true");
    await flush();
    resolveOpen({ issues: [issue(1)], hasMore: false });
    await flush();

    expect(listIssues).toHaveBeenLastCalledWith({ repoId: "r1", state: "closed", page: 1 });
    expect(rows()).toHaveLength(0);
    expect($("issueListStatus").textContent).toBe(t("ja", "issue.empty"));
  });

  it("行を押すと本文とコメントを Markdown として描き、HTML は解釈しない。一覧に戻れる", async () => {
    const listIssues = vi.fn().mockResolvedValue({ issues: [issue(5)], hasMore: false });
    const res: IssueGetResponse = {
      issue: { ...issue(5, { state: "closed", title: "<b>bold</b>" }), body: "# 手順\n\n<img src=x onerror=alert(1)>" },
      comments: [{ author: "hubot", body: "**直しました**", createdAt: "2026-12-03T00:00:00Z" }],
      commentsTruncated: true,
    };
    const getIssue = vi.fn().mockResolvedValue(res);
    mount({ listIssues, getIssue });
    ui!.openIssueModal("r1");
    await flush();
    rows()[0].click();

    expect($("issueListView").hidden).toBe(true);
    expect($("issueDetailView").hidden).toBe(false);
    expect(document.activeElement).toBe($("issueBackBtn"));
    await flush();

    expect(getIssue).toHaveBeenCalledWith({ repoId: "r1", number: 5 });
    const detail = $("issueDetail");
    expect(detail.querySelector(".issue-detail-title")!.textContent).toBe("#5<b>bold</b>");
    expect(detail.querySelector("b")).toBeNull();
    expect(detail.querySelector("img")).toBeNull();
    expect(detail.querySelector(".issue-badge")!.textContent).toBe(t("ja", "issue.stateClosed"));
    const posts = detail.querySelectorAll(".issue-post");
    expect(posts).toHaveLength(2);
    expect(posts[0].querySelector(".md h1")!.textContent).toBe("手順");
    expect(posts[1].querySelector(".md strong")!.textContent).toBe("直しました");
    expect(detail.querySelector(".issue-note")!.textContent).toBe(t("ja", "issue.commentsTruncated"));
    expect($<HTMLAnchorElement>("issueLink").hidden).toBe(false);
    expect($<HTMLAnchorElement>("issueLink").href).toBe("https://github.com/o/r/issues/5");

    $("issueBackBtn").click();
    expect($("issueListView").hidden).toBe(false);
    expect(document.activeElement).toBe(rows()[0]);
  });

  it("ホストのエラーをコードごとの文言にし、ホストの文言は title にだけ出す", async () => {
    const listIssues = vi.fn().mockRejectedValue({
      code: "INVALID_PARAM",
      message: "GitHub のリポジトリだけ対応しています",
      details: null,
    });
    mount({ listIssues });
    ui!.openIssueModal("r1");
    await flush();
    const status = $("issueListStatus");
    expect(status.textContent).toBe(t("ja", "issue.notGitHub"));
    expect(status.title).toBe("GitHub のリポジトリだけ対応しています");
    expect(status.dataset.error).toBe("true");

    // 同じ状態をもう一度押すと読み直す
    listIssues.mockResolvedValueOnce({ issues: [issue(1)], hasMore: false });
    $("issueStateOpen").click();
    await flush();
    expect(rows()).toHaveLength(1);
    expect(status.hidden).toBe(true);
  });

  it("切断中は読まずに案内を出し、つながったら読む", async () => {
    const listIssues = vi.fn().mockResolvedValue({ issues: [issue(1)], hasMore: false });
    mount({ listIssues });
    ui!.setConnected(false);
    ui!.openIssueModal("r1");
    await flush();
    expect(listIssues).not.toHaveBeenCalled();
    expect($("issueListStatus").textContent).toBe(t("ja", "issue.offline"));

    ui!.setConnected(true);
    await flush();
    expect(listIssues).toHaveBeenCalledTimes(1);
    expect(rows()).toHaveLength(1);
  });

  it("GitHub で開くのは https だけ", () => {
    expect(isSafeIssueUrl("https://github.com/o/r/issues/1")).toBe(true);
    expect(isSafeIssueUrl("javascript:alert(1)")).toBe(false);
    expect(isSafeIssueUrl("http://github.com/o/r/issues/1")).toBe(false);
    expect(isSafeIssueUrl("not a url")).toBe(false);
  });
});
