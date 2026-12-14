// チャットに添える画像（01「チャット（AI）」）。貼り付け・ドロップ・ファイル選択で足し、
// 入力欄の上に縮小表示して、送信で `chat.send` の `images` に入れる。

import type { ChatImage } from "../protocol.gen";

/** 1 回に添えられる枚数（ホストの attach.MaxImages と同じ） */
export const MAX_IMAGES = 4;
/** 1 回の合計（デコード後のバイト数。ホストの attach.MaxTotalBytes と同じ） */
export const MAX_TOTAL_BYTES = 8 << 20;
/** これを超える画像は縮めて送る */
const RESIZE_BYTES = 2 << 20;
/** 縮めるときの長辺 */
const MAX_EDGE = 2048;

export const IMAGE_TYPES: ReadonlyArray<string> = ["image/png", "image/jpeg", "image/gif", "image/webp"];

export interface PendingImage {
  image: ChatImage;
  /** 元のファイル名（貼り付けでは空のこともある） */
  name: string;
  /** デコード後のバイト数 */
  bytes: number;
}

export type AddImageError = "unsupported" | "tooMany" | "tooLarge";

function bytesOfBase64(b64: string): number {
  const pad = b64.endsWith("==") ? 2 : b64.endsWith("=") ? 1 : 0;
  return Math.floor((b64.length * 3) / 4) - pad;
}

function readAsBase64(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const url = String(reader.result ?? "");
      const comma = url.indexOf(",");
      resolve(comma >= 0 ? url.slice(comma + 1) : "");
    };
    reader.onerror = () => reject(reader.error ?? new Error("read failed"));
    reader.readAsDataURL(blob);
  });
}

/** 大きい画像を長辺 MAX_EDGE 以下に縮める。縮められない環境・必要ないときは元のまま */
async function shrinkIfNeeded(blob: Blob): Promise<Blob> {
  // アニメーションを壊さないよう GIF は縮めない
  if (blob.type === "image/gif") return blob;
  if (typeof createImageBitmap !== "function" || typeof document === "undefined") return blob;
  let bitmap: ImageBitmap;
  try {
    bitmap = await createImageBitmap(blob);
  } catch {
    return blob;
  }
  try {
    const edge = Math.max(bitmap.width, bitmap.height);
    if (edge <= MAX_EDGE && blob.size <= RESIZE_BYTES) return blob;
    const scale = Math.min(1, MAX_EDGE / edge);
    const canvas = document.createElement("canvas");
    canvas.width = Math.max(1, Math.round(bitmap.width * scale));
    canvas.height = Math.max(1, Math.round(bitmap.height * scale));
    const ctx = canvas.getContext("2d");
    if (!ctx) return blob;
    ctx.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
    const out = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/webp", 0.9));
    // WebP を書けないブラウザは PNG を返すことがある。小さくならなければ元のまま
    if (!out || !IMAGE_TYPES.includes(out.type) || (edge <= MAX_EDGE && out.size >= blob.size)) return blob;
    return out;
  } finally {
    bitmap.close();
  }
}

/** ファイルを送れる形にする。対応しない形式なら null */
export async function prepareImage(file: Blob & { name?: string }): Promise<PendingImage | null> {
  if (!IMAGE_TYPES.includes(file.type)) return null;
  const blob = await shrinkIfNeeded(file);
  const data = await readAsBase64(blob);
  return { image: { mimeType: blob.type, data }, name: file.name ?? "", bytes: bytesOfBase64(data) };
}

/** クリップボード・ドロップの中から画像のファイルを取り出す */
export function imageFilesOf(dt: DataTransfer | null): File[] {
  if (!dt) return [];
  const out: File[] = [];
  if (dt.items && dt.items.length > 0) {
    for (const item of Array.from(dt.items)) {
      if (item.kind !== "file") continue;
      const f = item.getAsFile();
      if (f && f.type.startsWith("image/")) out.push(f);
    }
    return out;
  }
  for (const f of Array.from(dt.files ?? [])) {
    if (f.type.startsWith("image/")) out.push(f);
  }
  return out;
}

export interface AttachmentTray {
  readonly el: HTMLElement;
  /** 画像を足す。足せなかった理由を返す（足せたものがあっても、最初の理由） */
  add(files: ReadonlyArray<Blob & { name?: string }>): Promise<AddImageError | null>;
  images(): ChatImage[];
  count(): number;
  clear(): void;
  setLabels(labels: { remove: string; image: (n: number) => string }): void;
}

/** 入力欄の上に並べる、送る前の画像の置き場 */
export function createAttachmentTray(onChange: () => void): AttachmentTray {
  const el = document.createElement("div");
  el.className = "composer-attachments";
  el.dataset.role = "chat-attachments";
  el.hidden = true;
  const items: PendingImage[] = [];
  let labels = { remove: "Remove", image: (n: number) => `Image ${n}` };

  function render(): void {
    el.replaceChildren();
    items.forEach((it, i) => {
      const item = document.createElement("div");
      item.className = "attach-item";
      const img = document.createElement("img");
      img.src = `data:${it.image.mimeType};base64,${it.image.data}`;
      img.alt = it.name || labels.image(i + 1);
      img.title = img.alt;
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "attach-remove";
      btn.dataset.index = String(i);
      btn.setAttribute("aria-label", `${labels.remove}: ${img.alt}`);
      btn.title = labels.remove;
      btn.textContent = "×";
      btn.addEventListener("click", (e) => {
        e.preventDefault();
        items.splice(i, 1);
        render();
        onChange();
      });
      item.append(img, btn);
      el.appendChild(item);
    });
    el.hidden = items.length === 0;
  }

  return {
    el,
    async add(files) {
      let firstError: AddImageError | null = null;
      for (const f of files) {
        if (items.length >= MAX_IMAGES) {
          firstError ??= "tooMany";
          break;
        }
        const p = await prepareImage(f);
        if (!p) {
          firstError ??= "unsupported";
          continue;
        }
        const total = items.reduce((n, it) => n + it.bytes, 0);
        if (items.length >= MAX_IMAGES) {
          firstError ??= "tooMany";
          break;
        }
        if (total + p.bytes > MAX_TOTAL_BYTES) {
          firstError ??= "tooLarge";
          continue;
        }
        items.push(p);
      }
      render();
      onChange();
      return firstError;
    },
    images: () => items.map((it) => it.image),
    count: () => items.length,
    clear() {
      if (items.length === 0) return;
      items.length = 0;
      render();
      onChange();
    },
    setLabels(next) {
      labels = next;
      render();
    },
  };
}
