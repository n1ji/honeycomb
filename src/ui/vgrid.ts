import { h } from "../util";

export interface VGridTile {
  min: number;
  extra: number;
  gap: number;
}

export interface VGridOptions {
  /** A grid of square tiles at least `min` wide with `extra` pixels of text under each. Without it: full-width rows of `rowH`. */
  tile?: VGridTile | (() => VGridTile);
  rowH?: number;
  /** Scrolls away above the items. */
  header?: HTMLElement;
  count: () => number;
  render: (i: number) => HTMLElement;
  empty?: () => string;
  /** Stable per-item signature so `patch` and resizes can reuse unchanged DOM nodes and covers. */
  sig?: (i: number) => string;
  /** Runs after items are mounted, moved or unmounted. */
  onRender?: () => void;
  /** Take over an existing scroller element in place instead of creating a new one. */
  el?: HTMLElement;
}

export interface VGrid {
  el: HTMLElement;
  spacer: HTMLElement;
  /** Redraw after the data changed. */
  refresh: () => void;
  /** Redraw at a scroll position (going back to a page). */
  restore: (top: number) => void;
  /** Draw the mounted items again where they are, for small changes (a dot, a count). */
  repaint: () => void;
  /** Reconcile mounted items by `sig`, reusing unchanged tiles in place so covers don't flicker. */
  patch: (update?: (i: number, node: HTMLElement) => void, top?: number) => void;
  /** Scroll just enough to bring item `i` into view (or center it), and ensure it is mounted. */
  scrollToIndex: (i: number, align?: "nearest" | "center") => void;
  /** Release listeners, observers and timers before handing `el` to another grid or dropping it. */
  dispose: () => void;
  cols: () => number;
  pageRows: () => number;
  getLive: (i: number) => HTMLElement | undefined;
  eachLive: (fn: (i: number, node: HTMLElement) => void) => void;
}

const OVERSCAN = 3;

/**
 * A scroller that only keeps the items near the viewport in the DOM. Items
 * stay mounted while they're in range, so covers don't reload on every scroll
 * frame; `<img data-src>` inside them is loaded once fast scrolling settles.
 */
export function vgrid(o: VGridOptions): VGrid {
  const spacer = h("div", { class: "vg-spacer" });
  const empty = h("div", { class: "ln-empty muted" });
  const reuse = o.el !== undefined;
  const el = o.el ?? h("div", { class: "vg", tabindex: 0 });
  const live = new Map<number, HTMLElement>();
  let frame = 0;
  let cols = 1;
  let cellW = 0;
  let cellH = o.rowH ?? 0;
  let lastTop = 0;
  let imgTimer = 0;

  const tileSpec = (): VGridTile | undefined => (typeof o.tile === "function" ? o.tile() : o.tile);

  const clear = () => {
    for (const node of live.values()) node.remove();
    live.clear();
  };

  const loadImages = () => {
    for (const img of spacer.querySelectorAll<HTMLImageElement>("img[data-src]")) {
      img.src = img.dataset.src!;
      delete img.dataset.src;
      if (img.complete && img.naturalWidth) img.classList.add("ready", "instant");
    }
  };

  const measure = (spec: VGridTile | undefined, width = spacer.clientWidth): boolean => {
    if (spec) {
      const { min, extra, gap } = spec;
      const c = Math.max(1, Math.floor((width + gap) / (min + gap)));
      const w = (width - gap * (c - 1)) / c;
      const nextH = w + extra + gap;
      const changed = c !== cols || w !== cellW || nextH !== cellH;
      cols = c;
      cellW = w;
      cellH = nextH;
      return changed;
    }
    const changed = width !== cellW;
    cellW = width;
    return changed;
  };

  const position = (node: HTMLElement, i: number, gap: number) => {
    node.style.width = `${cellW}px`;
    node.style.height = `${cellH - gap}px`;
    node.style.transform = `translate(${(i % cols) * (cellW + gap)}px, ${Math.floor(i / cols) * cellH}px)`;
  };

  const render = () => {
    if (frame) {
      cancelAnimationFrame(frame);
      frame = 0;
    }
    if (!el.clientHeight || !spacer.clientWidth) return;
    const n = o.count();
    const spec = tileSpec();
    const resized = measure(spec);
    if (resized && !o.sig) clear();
    spacer.style.height = `${Math.ceil(n / cols) * cellH}px`;
    empty.textContent = n ? "" : (o.empty?.() ?? "");

    const top = el.scrollTop - spacer.offsetTop;
    const first = cellH > 0 ? Math.max(0, Math.floor(top / cellH) - OVERSCAN) * cols : 0;
    const last = cellH > 0 ? Math.min(n, (Math.ceil((top + el.clientHeight) / cellH) + OVERSCAN) * cols) : 0;
    for (const [i, node] of live) {
      if (i < first || i >= last) {
        node.remove();
        live.delete(i);
      }
    }
    const gap = spec?.gap ?? 0;
    if (resized && o.sig) {
      for (const [i, node] of live) position(node, i, gap);
    }
    for (let i = first; i < last; i++) {
      if (live.has(i)) continue;
      const node = o.render(i);
      if (o.sig) node.dataset.vgSig = o.sig(i);
      position(node, i, gap);
      live.set(i, node);
      spacer.append(node);
    }

    const fast = Math.abs(el.scrollTop - lastTop) > cellH * 2;
    lastTop = el.scrollTop;
    clearTimeout(imgTimer);
    if (fast) imgTimer = window.setTimeout(loadImages, 120);
    else loadImages();
    o.onRender?.();
  };

  const patch = (update?: (i: number, node: HTMLElement) => void, top?: number) => {
    if (!o.sig) {
      if (top !== undefined) {
        clear();
        render();
        el.scrollTop = top;
        lastTop = el.scrollTop;
        render();
      } else {
        clear();
        render();
      }
      return;
    }
    if (frame) {
      cancelAnimationFrame(frame);
      frame = 0;
    }
    if (!el.clientHeight || !spacer.clientWidth) return;
    const n = o.count();
    const spec = tileSpec();
    const resized = measure(spec);
    spacer.style.height = `${Math.ceil(n / cols) * cellH}px`;
    empty.textContent = n ? "" : (o.empty?.() ?? "");
    if (top !== undefined) {
      el.scrollTop = top;
      lastTop = el.scrollTop;
    }

    const scrollTop = el.scrollTop - spacer.offsetTop;
    const first = cellH > 0 ? Math.max(0, Math.floor(scrollTop / cellH) - OVERSCAN) * cols : 0;
    const last = cellH > 0 ? Math.min(n, (Math.ceil((scrollTop + el.clientHeight) / cellH) + OVERSCAN) * cols) : 0;

    const pool = new Map<string, HTMLElement>();
    for (const node of live.values()) {
      const s = node.dataset.vgSig;
      if (s !== undefined && !pool.has(s)) pool.set(s, node);
      else node.remove();
    }
    live.clear();

    const gap = spec?.gap ?? 0;
    for (let i = first; i < last; i++) {
      const sig = o.sig(i);
      let node = pool.get(sig);
      if (node) {
        pool.delete(sig);
        if (resized) {
          position(node, i, gap);
        } else {
          node.style.transform = `translate(${(i % cols) * (cellW + gap)}px, ${Math.floor(i / cols) * cellH}px)`;
        }
        update?.(i, node);
      } else {
        node = o.render(i);
        node.dataset.vgSig = sig;
        position(node, i, gap);
        spacer.append(node);
      }
      live.set(i, node);
    }
    for (const stale of pool.values()) stale.remove();

    lastTop = el.scrollTop;
    clearTimeout(imgTimer);
    loadImages();
    o.onRender?.();
  };

  if (reuse) {
    // Size the new spacer before swapping children so the scroller's height never collapses.
    const prevSpacer = el.querySelector<HTMLElement>(":scope > .vg-spacer");
    const prevWidth = prevSpacer?.clientWidth ?? 0;
    if (prevWidth > 0) {
      measure(tileSpec(), prevWidth);
      spacer.style.height = `${Math.ceil(o.count() / cols) * cellH}px`;
    } else if (prevSpacer && prevSpacer.style.height) {
      spacer.style.height = prevSpacer.style.height;
    }
    if (o.header) el.replaceChildren(o.header, spacer, empty);
    else el.replaceChildren(spacer, empty);
  } else {
    if (o.header) el.append(o.header);
    el.append(spacer, empty);
  }

  const schedule = () => {
    if (!frame) frame = requestAnimationFrame(render);
  };
  el.addEventListener("scroll", schedule, { passive: true });
  const ro = new ResizeObserver(schedule);
  ro.observe(el);
  if (reuse) {
    lastTop = el.scrollTop;
    render();
  }

  return {
    el,
    spacer,
    refresh() {
      clear();
      render();
    },
    repaint() {
      for (const [i, old] of live) {
        const node = o.render(i);
        if (o.sig) node.dataset.vgSig = o.sig(i);
        node.style.cssText = old.style.cssText;
        old.replaceWith(node);
        live.set(i, node);
      }
      loadImages();
      o.onRender?.();
    },
    restore(top) {
      clear();
      render();
      if (el.scrollTop !== top) {
        el.scrollTop = top;
        lastTop = el.scrollTop;
        render();
      }
    },
    patch,
    scrollToIndex(i, align = "nearest") {
      if (!el.clientHeight || !spacer.clientWidth) return;
      if (!cellH) render();
      if (!cellH) return;
      const gap = tileSpec()?.gap ?? 0;
      const row = Math.floor(i / cols);
      const rowTop = spacer.offsetTop + row * cellH;
      const itemH = cellH - gap;
      if (align === "center") {
        el.scrollTop = Math.max(0, rowTop - (el.clientHeight - itemH) / 2);
      } else if (rowTop < el.scrollTop) {
        el.scrollTop = row === 0 ? 0 : Math.max(0, rowTop - 8);
      } else if (rowTop + itemH > el.scrollTop + el.clientHeight) {
        el.scrollTop = rowTop + itemH - el.clientHeight + 8;
      }
      lastTop = el.scrollTop;
      render();
    },
    dispose() {
      el.removeEventListener("scroll", schedule);
      ro.disconnect();
      if (frame) {
        cancelAnimationFrame(frame);
        frame = 0;
      }
      clearTimeout(imgTimer);
      imgTimer = 0;
    },
    cols: () => cols,
    pageRows: () => (cellH > 0 ? Math.max(1, Math.floor(el.clientHeight / cellH)) : 1),
    getLive: (i) => live.get(i),
    eachLive(fn) {
      for (const [i, node] of live) fn(i, node);
    },
  };
}
