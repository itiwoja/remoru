/** id で要素を引く小さな関数と、選択中の項目へハイライトを滑らせる `glide`。 */

export function getEl<T extends HTMLElement = HTMLElement>(id: string): T {
  const el = document.getElementById(id);
  if (!el) throw new Error(`Missing required element #${id}`);
  return el as T;
}

export function setText(id: string, value: string): void {
  const el = document.getElementById(id);
  if (el) el.textContent = value;
}

export function setTitle(id: string, value: string): void {
  const el = document.getElementById(id);
  if (el) el.title = value;
}

export function glide(hl: HTMLElement | null, target: HTMLElement | null, animate = true): void {
  if (!hl) return;
  const box = hl.parentElement;
  if (!target || !target.offsetParent || !box) {
    hl.style.display = "none";
    hl.dataset.vis = "";
    return;
  }
  let x = 0;
  let y = 0;
  let el: HTMLElement | null = target;
  while (el && el !== box) {
    x += el.offsetLeft;
    y += el.offsetTop;
    el = el.offsetParent as HTMLElement | null;
  }
  const wasVisible = hl.dataset.vis === "1";
  hl.style.display = "block";
  void hl.offsetWidth;
  hl.classList.toggle("anim", animate && wasVisible);
  hl.style.transform = `translate(${x}px, ${y}px)`;
  hl.style.width = `${target.offsetWidth}px`;
  hl.style.height = `${target.offsetHeight}px`;
  hl.dataset.vis = "1";
}
