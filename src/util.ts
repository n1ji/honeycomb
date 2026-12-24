type Attrs = Record<string, string | number | boolean | EventListener | undefined>;

/** Tiny DOM builder: h("div", { class: "x", onclick: fn }, child, "text"). */
export function h<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs: Attrs = {},
  ...children: (Node | string | null | undefined | false)[]
): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === undefined || v === false) continue;
    if (k.startsWith("on") && typeof v === "function") {
      el.addEventListener(k.slice(2), v as EventListener);
    } else if (k === "class") {
      el.className = String(v);
    } else if (v === true) {
      el.setAttribute(k, "");
    } else {
      el.setAttribute(k, String(v));
    }
  }
  for (const c of children) {
    if (c === null || c === undefined || c === false) continue;
    el.append(c);
  }
  return el;
}

export function $(sel: string): HTMLElement {
  const el = document.querySelector<HTMLElement>(sel);
  if (!el) throw new Error(`missing element ${sel}`);
  return el;
}

let segmenter: Intl.Segmenter | undefined;

/** The first letter or whole emoji of a name, for tiles without a cover. */
export function initial(name: string): string {
  const s = name.trim();
  if (!s) return "♫";
  if (!Intl.Segmenter) return [...s][0].toUpperCase();
  segmenter ??= new Intl.Segmenter();
  for (const { segment } of segmenter.segment(s)) return segment.toUpperCase();
  return "♫";
}

export function fmtTime(secs: number): string {
  if (!isFinite(secs) || secs < 0) secs = 0;
  const s = Math.floor(secs % 60);
  const m = Math.floor(secs / 60) % 60;
  const hrs = Math.floor(secs / 3600);
  const ss = String(s).padStart(2, "0");
  return hrs ? `${hrs}:${String(m).padStart(2, "0")}:${ss}` : `${m}:${ss}`;
}

export function fmtTotal(secs: number): string {
  if (secs >= 86400) return `${(secs / 86400).toFixed(1)} days`;
  const mins = Math.round(secs / 60);
  const hrs = Math.floor(mins / 60);
  const m = mins % 60;
  return hrs ? `${hrs} h ${m} min` : `${m} min`;
}

export function fmtDate(secs: number | null): string {
  return secs ? new Date(secs * 1000).toLocaleDateString() : "";
}

/** Five star spans for a 0-10 half-star rating; `data-star` is the star's number (1-5). */
export function stars(rating: number, cls = "stars"): HTMLElement {
  const el = h("span", { class: cls });
  for (let s = 1; s <= 5; s++) {
    const state = rating >= s * 2 ? "on" : rating === s * 2 - 1 ? "half" : "";
    el.append(h("span", { class: state, "data-star": s }, "★"));
  }
  return el;
}

/**
 * Move the items at `idxs` to sit together, in list order, before index `to`
 * of the original list. Returns the new list and where the moved items start.
 * Same rules as the player's `move_items`, so the queue and the view agree.
 */
export function moveItems<T>(list: T[], idxs: number[], to: number): { out: T[]; at: number } {
  const picked = new Set(idxs.filter((i) => i >= 0 && i < list.length));
  const end = Math.min(to, list.length);
  const at = end - [...picked].filter((i) => i < end).length;
  const rest = list.filter((_, i) => !picked.has(i));
  const moved = list.filter((_, i) => picked.has(i));
  return { out: [...rest.slice(0, at), ...moved, ...rest.slice(at)], at };
}

/** A heart that's filled when the track is loved. `data-love` makes it clickable. */
export function heart(loved: boolean, cls = "heart"): HTMLElement {
  // U+FE0E keeps it a text glyph, so it takes the accent colour instead of turning into an emoji.
  return h("span", { class: `${cls}${loved ? " on" : ""}`, "data-love": "", title: loved ? "Loved" : "Love" }, "♥\uFE0E");
}

/** Text form of a 0-10 rating, e.g. "★★½". */
export function starsText(rating: number): string {
  return "★".repeat(Math.floor(rating / 2)) + (rating % 2 ? "½" : "");
}

let toastTimer = 0;
export function toast(msg: string, isError = false) {
  const el = $("#toast");
  el.textContent = msg;
  el.className = isError ? "show error" : "show";
  clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => (el.className = ""), isError ? 6000 : 3000);
}

export const isMac = navigator.userAgent.includes("Mac");

/** Ctrl on Windows/Linux, Cmd on macOS. */
export function modKey(e: MouseEvent | KeyboardEvent): boolean {
  return isMac ? e.metaKey : e.ctrlKey;
}
