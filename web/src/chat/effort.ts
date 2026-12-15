// モデルと effort（考える深さ）の選択メニュー。状態は chat-ui が持ち、ここは描画と段の寄せ方だけ
import { formatHarnessName, type Key, type Lang, t } from "../core";
import type { AiModel, HarnessKind } from "../protocol.gen";

// Pi の thinking level の並び（ホストが ai.models の efforts[] を作るときと同じ順序）
const THINKING_LEVELS: ReadonlyArray<string> = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

// Pi の clampThinkingLevel と同じ寄せ方：そのまま使えれば維持し、使えなければ上位から近い段、
// なければ下位から近い段に寄せる。使える段が無ければ null
export function clampEffort(efforts: string[], requested: string | null): string | null {
  if (efforts.length === 0) return null;
  if (requested !== null && efforts.includes(requested)) return requested;
  if (requested !== null) {
    const idx = THINKING_LEVELS.indexOf(requested);
    if (idx >= 0) {
      for (let i = idx; i < THINKING_LEVELS.length; i += 1) {
        if (efforts.includes(THINKING_LEVELS[i])) return THINKING_LEVELS[i];
      }
      for (let i = idx - 1; i >= 0; i -= 1) {
        if (efforts.includes(THINKING_LEVELS[i])) return THINKING_LEVELS[i];
      }
    }
  }
  return null;
}

export function defaultEffortOf(model: AiModel): string | null {
  if (model.defaultEffort !== null && model.efforts.includes(model.defaultEffort)) {
    return model.defaultEffort;
  }
  return model.efforts[0] ?? null;
}

export function formatEffortLabel(lang: Lang, effort: string): string {
  // 一覧はハーネスが返す（ハードコードしない）。知っている段階だけ訳し、知らないものはそのまま出す
  if (effort === "off") return t(lang, "chat.effortOff");
  if (effort === "minimal") return t(lang, "chat.effortMinimal");
  if (effort === "xhigh") return t(lang, "chat.effortXhigh");
  if (effort === "low") return t(lang, "chat.effortLow");
  if (effort === "medium") return t(lang, "chat.effortMedium");
  if (effort === "high") return t(lang, "chat.effortHigh");
  if (effort === "max") return t(lang, "chat.effortMax");
  return effort;
}

/** メニューを描くときの選択状態 */
export interface ModelMenuView {
  lang: Lang;
  msg: (key: Key) => string;
  harnesses: ReadonlyArray<HarnessKind>;
  modelsByHarness: ReadonlyMap<HarnessKind, AiModel[]>;
  selectedHarness: HarnessKind | null;
  selectedModel: string;
  selectedEffort: string | null;
  /** 選んでいるモデル（無ければ null） */
  model: AiModel | null;
}

/** スライダーのドラッグを chat-ui へ知らせる */
export interface EffortDragHooks {
  onDragStart(): void;
  /** ドラッグ中に指している段（見た目だけ動かし、保存はしない） */
  onDragPreview(level: string): void;
  /** 離した。保存して作り直す */
  onDragEnd(): void;
}

/** モデルの段（ハーネスごと）と effort のスライダーを effortMenu に描き直す */
export function renderModelMenu(menu: HTMLElement, view: ModelMenuView, hooks: EffortDragHooks): void {
  const { msg } = view;
  const efforts = view.model?.efforts ?? [];
  // 作り直してもモデルの段のスクロール位置は保つ（選んだら先頭へ戻らないように）
  const prevScrollTop = menu.querySelector<HTMLElement>(".effort-models")?.scrollTop ?? 0;

  menu.replaceChildren();

  // 1 段目：ハーネスごとの見出し（Pi / Claude Code / Antigravity）の下にそのモデルを並べる。
  // モデルを選ぶとハーネスも決まる。モデルは正式なモデル名（name）で並べ、ID は title に出す
  // モデルが多いハーネス（Pi は数十）でもメニューが画面からはみ出さないよう、この段だけ縦に送る
  const list = document.createElement("div");
  list.className = "effort-models";
  for (const h of view.harnesses) {
    const group = document.createElement("div");
    group.className = "effort-group";
    group.dataset.harness = h;
    group.setAttribute("role", "group");
    const title = document.createElement("div");
    title.className = "effort-title";
    title.textContent = formatHarnessName(h);
    group.setAttribute("aria-label", title.textContent);
    group.appendChild(title);
    const models = view.modelsByHarness.get(h);
    if (!models || models.length === 0) {
      const emptyEl = document.createElement("div");
      emptyEl.className = "effort-empty";
      emptyEl.textContent = msg(models ? "chat.noModels" : "chat.modelsLoading");
      group.appendChild(emptyEl);
    }
    for (const m of models ?? []) {
      const item = document.createElement("button");
      item.type = "button";
      item.className = "effort-item";
      item.setAttribute("role", "menuitemradio");
      item.setAttribute(
        "aria-checked",
        String(h === view.selectedHarness && m.id === view.selectedModel),
      );
      item.dataset.harness = h;
      item.dataset.model = m.id;
      const nameSpan = document.createElement("span");
      nameSpan.className = "grow name";
      nameSpan.textContent = m.name || m.id;
      nameSpan.title = m.id;
      item.appendChild(nameSpan);
      group.appendChild(item);
    }
    list.appendChild(group);
  }
  menu.appendChild(list);
  list.scrollTop = prevScrollTop;

  // 2 段目：effort（efforts[] が空なら隠す）
  const effortSection = document.createElement("div");
  effortSection.className = "effort-section";
  effortSection.dataset.section = "effort";
  effortSection.hidden = efforts.length === 0;

  if (efforts.length > 0) {
    const sep2 = document.createElement("div");
    sep2.className = "effort-sep";
    effortSection.appendChild(sep2);

    const effortTitle = document.createElement("div");
    effortTitle.className = "effort-title";
    effortTitle.textContent = msg("chat.effort");
    effortSection.appendChild(effortTitle);
    effortSection.appendChild(buildEffortSlider(view, efforts, hooks));
  }

  menu.appendChild(effortSection);
}

// スライダー：軌道の上の点が段で、白いサムが選んでいる点に乗り、その文言がサムの上に出る
function buildEffortSlider(
  view: ModelMenuView,
  efforts: string[],
  hooks: EffortDragHooks,
): HTMLElement {
  const { lang, msg, selectedEffort } = view;
  const seg = document.createElement("div");
  seg.className = "eslider";
  seg.setAttribute("role", "radiogroup");
  seg.setAttribute("aria-label", msg("chat.effort"));
  seg.style.setProperty("--effort-cols", String(efforts.length));

  const selectedIdx = Math.max(0, selectedEffort !== null ? efforts.indexOf(selectedEffort) : 0);
  const label = document.createElement("span");
  label.className = "eslider-label";
  label.setAttribute("aria-hidden", "true");
  label.style.transform = `translateX(${selectedIdx * 100}%)`;
  label.textContent = formatEffortLabel(lang, efforts[selectedIdx] ?? "");
  seg.appendChild(label);

  const rail = document.createElement("div");
  rail.className = "eslider-rail";
  const track = document.createElement("span");
  track.className = "eslider-track";
  track.setAttribute("aria-hidden", "true");
  rail.appendChild(track);
  const thumb = document.createElement("span");
  thumb.className = "eslider-thumb";
  thumb.setAttribute("aria-hidden", "true");
  thumb.style.transform = `translateX(${selectedIdx * 100}%) translateY(-50%)`;
  rail.appendChild(thumb);

  efforts.forEach((level, idx) => {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.setAttribute("role", "radio");
    btn.setAttribute("aria-checked", String(level === selectedEffort));
    btn.setAttribute("aria-label", formatEffortLabel(lang, level));
    btn.title = formatEffortLabel(lang, level);
    btn.tabIndex = idx === selectedIdx ? 0 : -1;
    btn.dataset.effort = level;
    const dot = document.createElement("span");
    dot.className = "eslider-dot";
    dot.setAttribute("aria-hidden", "true");
    btn.appendChild(dot);
    rail.appendChild(btn);
  });
  seg.appendChild(rail);

  // ドラッグでも選べる。ドラッグ中はサムと文言だけ動かし、離したときに保存して作り直す
  let dragging = false;
  const showIndex = (idx: number): void => {
    const level = efforts[idx];
    if (!level) return;
    hooks.onDragPreview(level);
    thumb.style.transform = `translateX(${idx * 100}%) translateY(-50%)`;
    label.style.transform = `translateX(${idx * 100}%)`;
    label.textContent = formatEffortLabel(lang, level);
  };
  const pickIndex = (clientX: number): number => {
    const rect = rail.getBoundingClientRect();
    if (rect.width === 0) return selectedIdx;
    const ratio = Math.min(1, Math.max(0, (clientX - rect.left) / rect.width));
    return Math.round(ratio * (efforts.length - 1));
  };
  rail.addEventListener("pointerdown", (e) => {
    if (e.pointerType === "mouse" && e.button !== 0) return;
    dragging = true;
    hooks.onDragStart();
    try {
      rail.setPointerCapture(e.pointerId);
    } catch {
      // つかめなくてもクリックで選べる
    }
    showIndex(pickIndex(e.clientX));
  });
  rail.addEventListener("pointermove", (e) => {
    if (dragging) showIndex(pickIndex(e.clientX));
  });
  const endDrag = (): void => {
    if (!dragging) return;
    dragging = false;
    hooks.onDragEnd();
  };
  rail.addEventListener("pointerup", endDrag);
  rail.addEventListener("pointercancel", endDrag);
  return seg;
}

// 選んでいるモデルを、モデルの段の中だけで見える位置へ送る。
// scrollIntoView は外側の枠（3 ペインの入れ物）までスクロールさせることがあるので使わない
export function scrollCheckedModelIntoList(menu: HTMLElement): void {
  const list = menu.querySelector<HTMLElement>(".effort-models");
  const checked = list?.querySelector<HTMLElement>('[aria-checked="true"]');
  if (!list || !checked) return;
  const top = checked.offsetTop - list.offsetTop;
  const bottom = top + checked.offsetHeight;
  if (top < list.scrollTop || bottom > list.scrollTop + list.clientHeight) {
    list.scrollTop = Math.max(0, top - (list.clientHeight - checked.offsetHeight) / 2);
  }
}
