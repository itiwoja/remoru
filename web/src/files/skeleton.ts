/** 読み込み中に出すツリーとコードの骨組み。 */

export function createSkeletonTree(): HTMLElement {
  const wrap = document.createElement("div");
  wrap.className = "skel-tree";
  wrap.setAttribute("aria-hidden", "true");
  const depths = [0, 0, 1, 1, 2, 1, 0, 0];
  const widths = [88, 112, 96, 130, 104, 84, 120, 72];
  for (let i = 0; i < depths.length; i += 1) {
    const row = document.createElement("div");
    row.className = "skel-row";
    const pad = document.createElement("span");
    pad.style.width = `${depths[i] * 14}px`;
    pad.style.flex = "none";
    const icon = document.createElement("span");
    icon.className = "skel-bar skel-icon";
    icon.style.width = "14px";
    const label = document.createElement("span");
    label.className = "skel-bar";
    label.style.width = `${widths[i]}px`;
    row.append(pad, icon, label);
    wrap.appendChild(row);
  }
  return wrap;
}

export function createSkeletonCode(): HTMLElement {
  const wrap = document.createElement("div");
  wrap.className = "skel";
  wrap.setAttribute("aria-hidden", "true");
  const widths = [42, 64, 30, 58, 48, 22, 70, 52, 36, 60];
  for (const w of widths) {
    const row = document.createElement("div");
    row.className = "skel-row";
    const gutter = document.createElement("span");
    gutter.className = "skel-gutter";
    const gBar = document.createElement("span");
    gBar.className = "skel-bar";
    gBar.style.width = "14px";
    gutter.appendChild(gBar);
    const bar = document.createElement("span");
    bar.className = "skel-bar";
    bar.style.width = `${w}%`;
    row.append(gutter, bar);
    wrap.appendChild(row);
  }
  return wrap;
}
