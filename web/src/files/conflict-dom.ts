import { iconClose } from "../core";

/** SCR-013 衝突確認モーダルの DOM。ページになければ組み立てる（owned: true）。 */

export interface ConflictModalDom {
  overlay: HTMLElement;
  titleEl: HTMLElement;
  closeBtn: HTMLButtonElement;
  pathEl: HTMLElement;
  descEl: HTMLElement;
  errorEl: HTMLElement;
  overwriteBtn: HTMLButtonElement;
  reloadBtn: HTMLButtonElement;
  cancelBtn: HTMLButtonElement;
  owned: boolean;
}

export function resolveConflictModalDom(provided?: HTMLElement | null): ConflictModalDom {
  const existing = provided ?? document.getElementById("fileConflictModal");
  if (existing) {
    const titleEl = existing.querySelector<HTMLElement>("#fileConflictTitle");
    const closeBtn = existing.querySelector<HTMLButtonElement>("#closeFileConflict");
    const pathEl = existing.querySelector<HTMLElement>("#fileConflictPath");
    const descEl = existing.querySelector<HTMLElement>("#fileConflictDesc");
    const errorEl = existing.querySelector<HTMLElement>("#fileConflictError");
    const overwriteBtn = existing.querySelector<HTMLButtonElement>("#fileConflictOverwrite");
    const reloadBtn = existing.querySelector<HTMLButtonElement>("#fileConflictReload");
    const cancelBtn = existing.querySelector<HTMLButtonElement>("#fileConflictCancel");
    if (
      titleEl &&
      closeBtn &&
      pathEl &&
      descEl &&
      errorEl &&
      overwriteBtn &&
      reloadBtn &&
      cancelBtn
    ) {
      return {
        overlay: existing,
        titleEl,
        closeBtn,
        pathEl,
        descEl,
        errorEl,
        overwriteBtn,
        reloadBtn,
        cancelBtn,
        owned: false,
      };
    }
  }

  // テストなど最小 DOM 環境向けに動的に組み立てる
  const overlay = document.createElement("div");
  overlay.className = "overlay";
  overlay.id = "fileConflictModal";

  const modal = document.createElement("div");
  modal.className = "modal";
  modal.setAttribute("role", "dialog");
  modal.setAttribute("aria-modal", "true");
  modal.setAttribute("aria-labelledby", "fileConflictTitle");

  const head = document.createElement("div");
  head.className = "modal-head";
  const titleEl = document.createElement("h2");
  titleEl.id = "fileConflictTitle";
  const closeBtn = document.createElement("button");
  closeBtn.type = "button";
  closeBtn.className = "icon-btn modal-close";
  closeBtn.id = "closeFileConflict";
  closeBtn.appendChild(iconClose());
  head.append(titleEl, closeBtn);

  const body = document.createElement("div");
  body.className = "modal-body modal-form";
  const pathEl = document.createElement("div");
  pathEl.className = "modal-target";
  pathEl.id = "fileConflictPath";
  const descEl = document.createElement("p");
  descEl.className = "modal-warning";
  descEl.id = "fileConflictDesc";
  const errorEl = document.createElement("div");
  errorEl.className = "field-error";
  errorEl.id = "fileConflictError";
  errorEl.setAttribute("role", "alert");
  errorEl.hidden = true;

  const actions = document.createElement("div");
  actions.className = "modal-actions file-conflict-actions";
  const overwriteBtn = document.createElement("button");
  overwriteBtn.type = "button";
  overwriteBtn.className = "btn btn-primary";
  overwriteBtn.id = "fileConflictOverwrite";
  const reloadBtn = document.createElement("button");
  reloadBtn.type = "button";
  reloadBtn.className = "btn btn-ghost";
  reloadBtn.id = "fileConflictReload";
  const cancelBtn = document.createElement("button");
  cancelBtn.type = "button";
  cancelBtn.className = "btn btn-ghost";
  cancelBtn.id = "fileConflictCancel";
  actions.append(overwriteBtn, reloadBtn, cancelBtn);

  body.append(pathEl, descEl, errorEl, actions);
  modal.append(head, body);
  overlay.appendChild(modal);
  document.body.appendChild(overlay);

  return {
    overlay,
    titleEl,
    closeBtn,
    pathEl,
    descEl,
    errorEl,
    overwriteBtn,
    reloadBtn,
    cancelBtn,
    owned: true,
  };
}
