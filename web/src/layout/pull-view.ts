import { formatTemplate, type Key } from "../core";
import type { PullDetail, PullFile, PullReviewState } from "../protocol.gen";

/**
 * SCR-018 のプルリクエストの詳細で、ブランチ・変わったファイル（差分）・レビューを描く部品。
 * 差分は GitHub の patch（unified diff の hunk）を 1 行ずつ文字列として描き、HTML としては扱わない。
 */

export interface PullViewOptions {
  msg: (key: Key) => string;
  /** 差分を開いているファイル（描き直しても開いたままにする） */
  openFiles: Set<string>;
  /** レビューの本文などを描く（Markdown） */
  renderBody: (author: string, createdAt: string, body: string) => HTMLElement;
}

const REVIEW_STATE_KEY: Record<PullReviewState, Key> = {
  approved: "pull.stateApproved",
  changes_requested: "pull.stateChangesRequested",
  commented: "pull.stateCommented",
  dismissed: "pull.stateDismissed",
};

function el<K extends keyof HTMLElementTagNameMap>(tag: K, cls: string, text?: string): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
}

/** patch の 1 行の種類（+ 追加・- 削除・@@ hunk の見出し・それ以外は文脈） */
export function patchLineKind(line: string): "add" | "del" | "hunk" | "ctx" {
  if (line.startsWith("@@")) return "hunk";
  if (line.startsWith("+")) return "add";
  if (line.startsWith("-")) return "del";
  return "ctx";
}

function patchEl(file: PullFile, msg: (key: Key) => string): HTMLElement {
  if (!file.patch) return el("div", "pull-nopatch", msg("pull.noPatch"));
  const pre = el("pre", "pull-patch");
  for (const line of file.patch.split("\n")) {
    const row = el("span", "pull-line", line === "" ? " " : line);
    row.dataset.kind = patchLineKind(line);
    pre.append(row);
  }
  return pre;
}

/** ブランチ・規模・レビュー依頼の行 */
export function pullMetaEl(pull: PullDetail, msg: (key: Key) => string): HTMLElement {
  const meta = el("div", "issue-detail-meta pull-meta");
  meta.append(
    el("code", "pull-branches", formatTemplate(msg("pull.branches"), { head: pull.head, base: pull.base })),
    el(
      "span",
      "pull-stats",
      formatTemplate(msg("pull.stats"), {
        files: String(pull.changedFiles),
        add: String(pull.additions),
        del: String(pull.deletions),
      }),
    ),
  );
  if (pull.requestedReviewers.length > 0) {
    meta.append(
      el("span", "pull-reviewers", formatTemplate(msg("pull.reviewers"), { names: pull.requestedReviewers.join(", ") })),
    );
  }
  return meta;
}

/** 変わったファイル（開くと差分）とレビューの一覧 */
export function pullSectionsEl(pull: PullDetail, options: PullViewOptions): HTMLElement[] {
  const { msg, openFiles } = options;
  const out: HTMLElement[] = [];

  if (pull.reviews.length > 0) {
    const section = el("section", "pull-section");
    section.append(el("h3", "pull-section-title", msg("pull.reviews")));
    for (const r of pull.reviews) {
      const box = options.renderBody(r.author, r.submittedAt, r.body);
      box.classList.add("pull-review");
      const badge = el("span", "pull-review-state", msg(REVIEW_STATE_KEY[r.state] ?? "pull.stateCommented"));
      badge.dataset.state = r.state;
      box.querySelector(".issue-post-head")?.append(badge);
      section.append(box);
    }
    out.push(section);
  }

  const files = el("section", "pull-section");
  files.append(el("h3", "pull-section-title", msg("pull.files")));
  for (const f of pull.files) {
    const d = el("details", "pull-file");
    d.open = openFiles.has(f.path);
    d.dataset.path = f.path;
    const sum = el("summary", "pull-file-head");
    const status = el("span", "pull-file-status", f.status);
    status.dataset.status = f.status;
    sum.append(
      status,
      el("span", "pull-file-path", f.path),
      el("span", "pull-file-add", `+${f.additions}`),
      el("span", "pull-file-del", `−${f.deletions}`),
    );
    d.append(sum);
    // 差分は開いたときだけ組み立てる（大きなプルリクエストでも描き直しを軽くする）
    if (d.open) d.append(patchEl(f, msg));
    d.addEventListener("toggle", () => {
      if (d.open) {
        openFiles.add(f.path);
        if (!d.querySelector(".pull-patch, .pull-nopatch")) d.append(patchEl(f, msg));
      } else {
        openFiles.delete(f.path);
      }
    });
    files.append(d);
  }
  if (pull.filesTruncated) files.append(el("div", "issue-note", msg("pull.filesTruncated")));
  out.push(files);
  return out;
}
