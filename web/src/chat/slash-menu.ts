// 入力中の `/` コマンドの候補（入力欄の上に浮く）。↑↓・Enter・Tab・Esc・クリックで選ぶ

/** スラッシュコマンドの補完候補1つ */
export interface SlashSuggestion {
  /** 選んだときに入力全体を置き換える文字列 */
  insertText: string;
  label: string;
  detail?: string;
}

export interface SlashMenuOptions {
  inputEl: HTMLTextAreaElement;
  composerEl: HTMLElement;
  signal: AbortSignal;
  /** 候補を作る。無ければ候補は出さない */
  getSuggestions?: (text: string) => SlashSuggestion[];
  /** いま候補を出してよいか（IME で変換中・破棄後は出さない） */
  canShow: () => boolean;
  /** 候補を入力欄へ入れたあと（送信ボタンの状態を合わせる） */
  onApplied: () => void;
}

export interface SlashMenu {
  isOpen(): boolean;
  hide(): void;
  /** 現在の入力から候補を作り直して表示する。候補が無ければ隠す */
  refresh(resetIndex?: boolean): void;
  /** Esc や送信のあと、次に打つまで候補を出さない */
  suppress(): void;
  /** 打ち直したので、また候補を出す */
  unsuppress(): void;
  /** 入力欄の keydown。候補の操作に使ったら true（既定の動きは止めてある） */
  handleKeydown(e: KeyboardEvent): boolean;
  destroy(): void;
}

export function createSlashMenu(options: SlashMenuOptions): SlashMenu {
  const { inputEl, composerEl, signal } = options;
  let items: SlashSuggestion[] = [];
  let index = 0;
  let suppressed = false;

  // 入力欄の直前に置く
  const el = document.createElement("div");
  el.className = "slash-menu";
  el.id = "chat-slash-menu";
  el.dataset.role = "chat-slash-menu";
  el.setAttribute("role", "listbox");
  el.hidden = true;
  (inputEl.parentElement ?? composerEl).insertBefore(el, inputEl);
  inputEl.setAttribute("aria-autocomplete", "list");

  function isOpen(): boolean {
    return !el.hidden && items.length > 0;
  }

  function hide(): void {
    items = [];
    el.hidden = true;
    el.replaceChildren();
    inputEl.removeAttribute("aria-expanded");
    inputEl.removeAttribute("aria-controls");
    inputEl.removeAttribute("aria-activedescendant");
  }

  function syncSelection(): void {
    for (let i = 0; i < el.children.length; i += 1) {
      const child = el.children[i];
      if (child instanceof HTMLElement) {
        child.setAttribute("aria-selected", String(i === index));
      }
    }
    const selected = el.children[index];
    if (selected instanceof HTMLElement) {
      inputEl.setAttribute("aria-activedescendant", selected.id);
      try {
        selected.scrollIntoView?.({ block: "nearest" });
      } catch {
        // スクロールできなくても候補の選択自体はできる
      }
    }
  }

  function refresh(resetIndex = false): void {
    if (resetIndex) index = 0;
    if (!options.getSuggestions || suppressed || !options.canShow()) {
      hide();
      return;
    }
    const next = options.getSuggestions(inputEl.value);
    if (next.length === 0) {
      hide();
      return;
    }
    items = next;
    index = Math.min(Math.max(0, index), next.length - 1);
    const buttons = next.map((item, i) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "slash-item";
      btn.id = `chat-slash-item-${i}`;
      btn.dataset.role = "chat-slash-item";
      btn.dataset.index = String(i);
      btn.setAttribute("role", "option");
      btn.setAttribute("aria-selected", String(i === index));
      const nameEl = document.createElement("span");
      nameEl.className = "slash-item-name";
      nameEl.textContent = item.label;
      btn.appendChild(nameEl);
      if (item.detail) {
        const detailEl = document.createElement("span");
        detailEl.className = "slash-item-detail";
        detailEl.textContent = item.detail;
        btn.appendChild(detailEl);
      }
      return btn;
    });
    el.replaceChildren(...buttons);
    el.hidden = false;
    inputEl.setAttribute("aria-expanded", "true");
    inputEl.setAttribute("aria-controls", el.id);
    syncSelection();
  }

  function apply(item: SlashSuggestion): void {
    inputEl.value = item.insertText;
    suppressed = false;
    inputEl.focus();
    try {
      inputEl.setSelectionRange(item.insertText.length, item.insertText.length);
    } catch {
      // キャレット位置が合わなくても入力自体は反映されている
    }
    options.onApplied();
    refresh(true);
  }

  function consume(e: KeyboardEvent): true {
    e.preventDefault();
    e.stopImmediatePropagation();
    return true;
  }

  function handleKeydown(e: KeyboardEvent): boolean {
    // 候補が出ている間は ↑↓・Tab・Esc と、補完してからの Enter を候補操作に使う
    if (!isOpen()) return false;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      const delta = e.key === "ArrowDown" ? 1 : -1;
      index = (index + delta + items.length) % items.length;
      syncSelection();
      return consume(e);
    }
    if (e.key === "Escape") {
      suppressed = true;
      hide();
      return consume(e);
    }
    const selected = items[index];
    if (selected && e.key === "Tab") {
      consume(e);
      apply(selected);
      return true;
    }
    // Enter: 入力が候補と一致していれば送信に進み、途中ならまず補完する
    if (selected && e.key === "Enter" && selected.insertText !== inputEl.value.trim()) {
      consume(e);
      apply(selected);
      return true;
    }
    return false;
  }

  el.addEventListener(
    "mouseover",
    (e: MouseEvent) => {
      const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>("button[data-index]");
      if (!btn) return;
      const idx = Number(btn.dataset.index);
      if (Number.isInteger(idx) && idx !== index) {
        index = idx;
        syncSelection();
      }
    },
    { signal },
  );
  el.addEventListener(
    "mousedown",
    (e: MouseEvent) => {
      const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>("button[data-index]");
      if (!btn) return;
      e.preventDefault();
      const item = items[Number(btn.dataset.index)];
      if (item) apply(item);
    },
    { signal },
  );

  return {
    isOpen,
    hide,
    refresh,
    suppress() {
      suppressed = true;
      hide();
    },
    unsuppress() {
      suppressed = false;
    },
    handleKeydown,
    destroy() {
      el.remove();
    },
  };
}
