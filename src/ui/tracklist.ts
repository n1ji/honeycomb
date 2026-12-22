import { api, Track } from "../api";
import { artistOf, SortKey, store } from "../store";
import { $, fmtDate, fmtTime, h, heart, modKey, moveItems, stars } from "../util";
import { canEdit, openTrackMenu, removeSelected, run, setLoved, setRating } from "./actions";
import { openColumnsCustomizer, setLayoutSetting } from "./customize";
import { dragFrom, saveSetting } from "./layout";
import { MenuItem, openMenu, SEP } from "./menu";
import { mode } from "./mode";
import { renderQueueOffer } from "./queueoffer";
import { coversControl, isCoversActive, onTrackViewChange, tracklistControl } from "./trackview";
import { columnsMinWidth, columnTrack, ColTrack } from "./tracklistlib";

const rowH = () => (store.settings.density === "compact" ? 22 : 26);
const OVERSCAN = 8;

interface Col extends ColTrack {
  key: SortKey;
  label: string;
  /** Name in menus when the header label is too short to say what it is. */
  menuLabel?: string;
  cls?: string;
  render?: (t: Track, row: number) => string;
}

/** Every column the list can show; `layout.columnsShown` picks which ones and their order. */
export const COLS: Col[] = [
  { key: "trackNo", label: "#", menuLabel: "Track number", width: "44px", cls: "num" },
  { key: "title", label: "Title", min: 80, grow: 2 },
  { key: "artist", label: "Artist", min: 60, grow: 1.3 },
  { key: "album", label: "Album", min: 60, grow: 1.3 },
  { key: "year", label: "Year", width: "52px", cls: "num", render: (t) => (t.year ? String(t.year) : "") },
  { key: "genre", label: "Genre", min: 44, grow: 0.7 },
  { key: "duration", label: "Time", width: "56px", cls: "num", render: (t) => fmtTime(t.duration) },
  { key: "loved", label: "♥\uFE0E", menuLabel: "Loved", width: "32px", cls: "loved" },
  { key: "rating", label: "Rating", width: "90px" },
  { key: "playCount", label: "Plays", width: "50px", cls: "num", render: (t) => (t.playCount ? String(t.playCount) : "") },
  { key: "albumArtist", label: "Album Artist", min: 60, grow: 1.2 },
  { key: "composer", label: "Composer", min: 60, grow: 1 },
  { key: "discNo", label: "Disc", width: "44px", cls: "num", render: (t) => (t.discNo ? String(t.discNo) : "") },
  { key: "format", label: "Format", width: "64px" },
  { key: "bitrate", label: "Bitrate", width: "74px", cls: "num", render: (t) => (t.bitrate ? `${t.bitrate} kbps` : "") },
  {
    key: "sampleRate",
    label: "Sample Rate",
    width: "84px",
    cls: "num",
    render: (t) => (t.sampleRate ? `${(t.sampleRate / 1000).toFixed(1)} kHz` : ""),
  },
  { key: "bitDepth", label: "Bit Depth", width: "70px", cls: "num", render: (t) => (t.bitDepth ? `${t.bitDepth}-bit` : "") },
  { key: "bpm", label: "BPM", menuLabel: "BPM (Sound analysis plugin)", width: "52px", cls: "num", render: (t) => (t.bpm ? String(Math.round(t.bpm)) : "") },
  { key: "grit", label: "Grit", menuLabel: "Grit (Sound analysis plugin)", width: "52px", cls: "num", render: (t) => (t.grit ?? "").toString() },
  { key: "punch", label: "Punch", menuLabel: "Punch (Sound analysis plugin)", width: "56px", cls: "num", render: (t) => (t.punch ?? "").toString() },
  { key: "density", label: "Density", menuLabel: "Density (Sound analysis plugin)", width: "64px", cls: "num", render: (t) => (t.density ?? "").toString() },
  { key: "dateAdded", label: "Added", menuLabel: "Date added", width: "92px", cls: "num", render: (t) => fmtDate(t.dateAdded) },
  { key: "lastPlayed", label: "Last Played", width: "92px", cls: "num", render: (t) => fmtDate(t.lastPlayed) },
  { key: "comment", label: "Comment", min: 60, grow: 1 },
];

export const DEFAULT_COLUMNS = ["trackNo", "title", "artist", "album", "year", "genre", "duration", "loved", "rating", "playCount"];
const COLS_SHOWN = "layout.columnsShown";
const BY_KEY = new Map(COLS.map((c) => [c.key as string, c]));

/** Keys of the shown columns, in order. Title is always shown. */
export function shownColumns(): string[] {
  const keys = (store.settings[COLS_SHOWN] ?? "").split(" ").filter((k) => BY_KEY.has(k));
  if (!keys.length) return DEFAULT_COLUMNS;
  return keys.includes("title") ? keys : ["title", ...keys];
}

const shown = (): Col[] => shownColumns().map((k) => BY_KEY.get(k)!);

const saveColumns = (keys: string[]) => setLayoutSetting(COLS_SHOWN, keys.join(" "));

const COL_WIDTHS = "layout.columns";

/** Columns the user resized, in pixels. Others keep their flexible default. */
function colWidths(): Record<string, number> {
  try {
    return JSON.parse(store.settings[COL_WIDTHS] || "{}");
  } catch {
    return {};
  }
}

/** Header and rows share one grid template and minimum width through CSS variables. */
function applyColumns(widths = colWidths()) {
  const cols = shown();
  const root = $("#tracklist");
  root.style.setProperty("--tl-cols", cols.map((c) => columnTrack(c, widths[c.key])).join(" "));
  root.style.setProperty("--tl-min", `${columnsMinWidth(cols, widths)}px`);
}

let scroller: HTMLElement;
let spacer: HTMLElement;
let rowsEl: HTMLElement;
let header: HTMLElement;
let empty: HTMLElement;
let frame = 0;
let dirty = false;
let pendingReset = false;
let headerDirty = false;
let colsDirty = false;
let savedScrollTop = 0;
let lastScrollTop = -1;
let lastScrollLeft = 0;
let lastSb = -1;
let lastHPad = -1;
/** Extra bottom padding while a macOS overlay horizontal scrollbar is active, so the last row clears it. */
let hOverlayPad = 0;
/** Line showing where dragged rows will land. */
let dropLine: HTMLElement;
/** Positions in `viewIds` of rows being dragged inside the list, while a drag is on. */
let dragging: number[] | null = null;

const isVisible = () => mode() === "advanced" && !isCoversActive();

/** In playlists and the queue the first column is the row's position, not the track number. */
function positional(): boolean {
  return store.view.kind === "queue" || (store.view.kind === "playlist" && store.currentPlaylist?.kind === "manual");
}

export function mountTrackList() {
  const root = $("#tracklist");
  header = h("div", { class: "tl-header" });
  const head = h("div", { class: "tl-head" }, h("div", { class: "tl-head-clip" }, header));
  applyColumns();
  scroller = h("div", { class: "tl-scroll", tabindex: 0 });
  spacer = h("div", { class: "tl-spacer" });
  rowsEl = h("div", { class: "tl-rows" });
  empty = h("div", { class: "tl-empty" });
  dropLine = h("div", { class: "tl-drop" });
  spacer.append(rowsEl, dropLine);
  scroller.append(spacer, empty);
  root.append(head, scroller);

  const syncHeaderScroll = () => {
    const sl = scroller.scrollLeft;
    if (sl === lastScrollLeft) return;
    lastScrollLeft = sl;
    header.style.transform = sl ? `translateX(${-sl}px)` : "";
  };

  const syncMetrics = () => {
    if (!isVisible() || !scroller.offsetWidth) return;
    const sb = Math.max(0, scroller.offsetWidth - scroller.clientWidth);
    if (sb !== lastSb) {
      lastSb = sb;
      root.style.setProperty("--tl-sb", `${sb}px`);
    }
    const hBar = scroller.offsetHeight - scroller.clientHeight;
    const pad = scroller.scrollWidth > scroller.clientWidth && hBar === 0 ? 14 : 0;
    if (pad !== lastHPad) {
      lastHPad = pad;
      hOverlayPad = pad;
      scroller.style.paddingBottom = pad ? `${pad}px` : "";
    }
    syncHeaderScroll();
  };

  if (isVisible()) renderHeader();
  else headerDirty = true;
  scroller.addEventListener("scroll", () => {
    syncHeaderScroll();
    if (isVisible()) savedScrollTop = scroller.scrollTop;
    if (scroller.scrollTop !== lastScrollTop) schedule();
  });
  const ro = new ResizeObserver(() => {
    syncMetrics();
    schedule();
  });
  ro.observe(scroller);
  ro.observe(spacer);

  rowsEl.addEventListener("mousedown", onRowMouseDown);
  rowsEl.addEventListener("dblclick", (e) => {
    clearTimeout(goTimer);
    const i = rowIndex(e);
    if (i >= 0 && !(e.target as HTMLElement).dataset.star) store.playVisible(i);
  });
  rowsEl.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    const i = rowIndex(e);
    if (i < 0) return;
    if (!store.selection.has(i)) select(i, false, false);
    openTrackMenu(e.clientX, e.clientY);
  });
  rowsEl.addEventListener("dragstart", (e) => {
    clearTimeout(goTimer);
    const i = rowIndex(e);
    if (i < 0 || !e.dataTransfer) return;
    if (!store.selection.has(i)) select(i, false, false);
    e.dataTransfer.setData("application/x-honeycomb-tracks", JSON.stringify(store.selectedIds()));
    // Copy onto a playlist in the sidebar; move when reordering this list.
    e.dataTransfer.effectAllowed = "copyMove";
    dragging = canReorder() ? [...store.selection].sort((a, b) => a - b).map((r) => store.visibleSource[r]) : null;
  });
  scroller.addEventListener("dragover", onReorderOver);
  scroller.addEventListener("dragleave", (e) => {
    if (!scroller.contains(e.relatedTarget as Node)) dropLine.style.display = "none";
  });
  scroller.addEventListener("drop", (e) => {
    const to = dropTarget(e);
    dropLine.style.display = "none";
    if (!dragging || to === null) return;
    e.preventDefault();
    void run(() => reorder(dragging!, to));
  });
  rowsEl.addEventListener("dragend", () => {
    dragging = null;
    dropLine.style.display = "none";
  });
  scroller.addEventListener("keydown", onKey);

  const catchUp = () => {
    if (!isVisible()) return;
    if (colsDirty) {
      colsDirty = false;
      applyColumns();
    }
    if (headerDirty) {
      headerDirty = false;
      renderHeader();
    }
    if (pendingReset) {
      pendingReset = false;
      cursor = -1;
      savedScrollTop = 0;
      scroller.scrollTop = 0;
      dirty = true;
    } else if (scroller.scrollTop !== savedScrollTop) {
      scroller.scrollTop = savedScrollTop;
      dirty = true;
    }
    if (dirty) {
      dirty = false;
      render();
    }
    syncHeaderScroll();
  };

  const applyVisibility = (sync: boolean) => {
    const show = !isCoversActive();
    if (!show && !root.hidden) {
      if (mode() === "advanced") savedScrollTop = scroller.scrollTop;
      clearTimeout(goTimer);
      dragging = null;
      dropLine.style.display = "none";
      if (frame) {
        cancelAnimationFrame(frame);
        frame = 0;
      }
    }
    root.hidden = !show;
    if (show && sync && mode() === "advanced") catchUp();
  };

  onTrackViewChange(applyVisibility);
  tracklistControl.focus = () => {
    if (isVisible()) scroller.focus({ preventScroll: true });
  };

  store.on("visible", () => {
    if (!isVisible()) {
      dirty = true;
      headerDirty = true;
      if (store.listReset) pendingReset = true;
      return;
    }
    if (colsDirty) {
      colsDirty = false;
      applyColumns();
    }
    headerDirty = false;
    renderHeader();
    if (store.listReset || pendingReset) {
      pendingReset = false;
      cursor = -1;
      scroller.scrollTop = 0;
      savedScrollTop = 0;
    }
    schedule();
  });
  store.on("selection", schedule);
  store.on("tracks", schedule);
  store.on("queue", schedule);
  store.on("remoteQueue", schedule);
  store.on("settings", () => {
    if (!isVisible()) {
      colsDirty = true;
      headerDirty = true;
      dirty = true;
      return;
    }
    applyColumns();
    renderHeader();
    schedule();
  });
  store.on("mode", () => {
    if (isVisible()) catchUp();
  });
  head.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    openColumnsMenu(e.clientX, e.clientY);
  });
  let lastTrack: number | null = null;
  store.on("tick", () => {
    if (store.tick.trackId !== lastTrack) {
      lastTrack = store.tick.trackId;
      schedule();
    }
  });
  applyVisibility(false);
}

function renderHeader() {
  header.replaceChildren(
    ...shown().map((c) => {
      const sorted = store.sort?.key === c.key;
      const cell = h(
        "div",
        {
          class: `tl-cell ${c.cls ?? ""} ${sorted ? "sorted" : ""}`,
          title: c.menuLabel ?? "",
          onclick: () => {
            if (!justDragged) store.setSort(c.key);
          },
        },
        c.label,
        sorted ? h("span", { class: "arrow" }, store.sort!.desc ? "▼" : "▲") : null,
      );
      cell.addEventListener("pointerdown", (e) => startColumnDrag(e, c.key, cell));
      cell.append(resizeHandle(c, cell));
      return cell;
    }),
  );
}

/** Right-click on the header: tick columns on and off. */
function openColumnsMenu(x: number, y: number) {
  const keys = shownColumns();
  const items: MenuItem[] = COLS.map((c) => {
    const on = keys.includes(c.key);
    return {
      label: `${on ? "✓" : "\u2003"}  ${c.menuLabel ?? c.label}`,
      disabled: c.key === "title",
      action: () => void saveColumns(on ? keys.filter((k) => k !== c.key) : [...keys, c.key]),
    };
  });
  openMenu(x, y, [
    ...items,
    SEP,
    { label: "Customize columns…", action: openColumnsCustomizer },
    { label: "Reset columns", action: () => void saveColumns([]) },
  ]);
}

/** Set after a header drag so the click that ends it doesn't also sort. */
let justDragged = false;

/** Drag a header cell sideways to move its column. A plain click still sorts. */
function startColumnDrag(e: PointerEvent, key: string, cell: HTMLElement) {
  if (e.button !== 0) return;
  const x0 = e.clientX;
  const cells = [...header.children] as HTMLElement[];
  const marker = h("div", { class: "col-drop" });
  let dragging = false;
  let slot = -1;
  const move = (ev: PointerEvent) => {
    if (!dragging) {
      if (Math.abs(ev.clientX - x0) < 6) return;
      dragging = true;
      cell.classList.add("dragging");
      header.append(marker);
      document.body.classList.add("resizing");
      document.body.style.cursor = "grabbing";
    }
    // The gap nearest the pointer: before the first cell whose middle is to its right.
    const rects = cells.map((c) => c.getBoundingClientRect());
    slot = rects.findIndex((r) => ev.clientX < r.left + r.width / 2);
    if (slot < 0) slot = cells.length;
    const hRect = header.getBoundingClientRect();
    const x = slot < cells.length ? rects[slot].left : rects[rects.length - 1].right;
    marker.style.left = `${Math.max(0, Math.min(hRect.width - 2, x - hRect.left - 1))}px`;
  };
  const up = () => {
    window.removeEventListener("pointermove", move);
    if (!dragging) return;
    cell.classList.remove("dragging");
    marker.remove();
    document.body.classList.remove("resizing");
    document.body.style.cursor = "";
    justDragged = true;
    setTimeout(() => (justDragged = false));
    const keys = [...shownColumns()];
    const from = keys.indexOf(key);
    const to = slot > from ? slot - 1 : slot;
    if (from < 0 || to === from) return;
    keys.splice(to, 0, keys.splice(from, 1)[0]);
    void saveColumns(keys);
  };
  window.addEventListener("pointermove", move);
  window.addEventListener("pointerup", up, { once: true });
  window.addEventListener("pointercancel", up, { once: true });
}

/** Drag a header cell's right edge to set that column's width; double-click resets it. */
function resizeHandle(c: Col, cell: HTMLElement): HTMLElement {
  const handle = h("span", { class: "col-resize", title: "Drag to resize, double-click to reset" });
  let start = 0;
  let widths: Record<string, number> = {};
  handle.addEventListener(
    "pointerdown",
    () => {
      start = cell.getBoundingClientRect().width;
      widths = colWidths();
    },
    { capture: true },
  );
  dragFrom(
    handle,
    "col-resize",
    (dx) => {
      widths[c.key] = Math.round(Math.max(36, start + dx));
      applyColumns(widths);
    },
    () => void saveSetting(COL_WIDTHS, JSON.stringify(widths)),
  );
  handle.addEventListener("dblclick", (e) => {
    e.stopPropagation();
    const w = colWidths();
    delete w[c.key];
    applyColumns(w);
    void saveSetting(COL_WIDTHS, JSON.stringify(w));
  });
  return handle;
}

function schedule() {
  if (!isVisible()) {
    dirty = true;
    return;
  }
  if (!frame) frame = requestAnimationFrame(render);
}

function render() {
  frame = 0;
  if (!isVisible()) {
    dirty = true;
    return;
  }
  dirty = false;
  const rows = store.visible;
  const height = `${rows.length * rowH()}px`;
  if (spacer.style.height !== height) spacer.style.height = height;
  lastScrollTop = scroller.scrollTop;
  if (rows.length) {
    empty.replaceChildren();
  } else if (store.view.kind === "queue" && !store.search && store.queue.trackIds.length === 0 && store.remoteQueue) {
    const offer = renderQueueOffer(store.remoteQueue);
    if (offer) empty.replaceChildren(offer);
    else empty.textContent = "Nothing here yet.";
  } else {
    empty.textContent =
      store.tracks.size === 0
        ? "Your library is empty. Open Settings (⚙) and add a music folder."
        : store.search
          ? "No tracks match your search."
          : "Nothing here yet.";
  }

  const first = Math.max(0, Math.floor(scroller.scrollTop / rowH()) - OVERSCAN);
  const last = Math.min(rows.length, Math.ceil((scroller.scrollTop + scroller.clientHeight) / rowH()) + OVERSCAN);

  const playingId = store.tick.trackId;
  const inQueue = store.view.kind === "queue";
  const pos = positional();
  const cols = shown();
  const out: HTMLElement[] = [];
  for (let i = first; i < last; i++) {
    const t = rows[i];
    const playing = inQueue ? store.visibleSource[i] === store.queue.current : t.id === playingId;
    const row = h("div", {
      class: `tl-row${store.selection.has(i) ? " selected" : ""}${playing ? " playing" : ""}${i % 2 ? " odd" : ""}`,
      "data-index": i,
      draggable: "true",
    });
    row.style.transform = `translateY(${i * rowH()}px)`;
    row.style.height = `${rowH()}px`;
    for (const c of cols) {
      let cell: HTMLElement;
      if (c.key === "rating") {
        cell = h("div", { class: "tl-cell rating" }, stars(t.rating));
      } else if (c.key === "loved") {
        cell = h("div", { class: "tl-cell loved" }, heart(t.loved));
      } else if (c.key === "trackNo") {
        const n = pos ? String(store.visibleSource[i] + 1) : t.trackNo ? String(t.trackNo) : "";
        cell = h("div", { class: "tl-cell num" }, playing ? h("span", { class: "eq" }, "♪") : n);
      } else {
        const text = c.render ? c.render(t, i) : String(t[c.key] ?? "");
        // Artist and album names are links to that artist or album.
        const link = LINKED.has(c.key) && text ? h("span", { class: "tl-link", "data-go": c.key }, text) : text;
        cell = h("div", { class: `tl-cell ${c.cls ?? ""}`, title: text }, c.key === "title" ? offlineMark(t.id) : null, link);
      }
      row.append(cell);
    }
    out.push(row);
  }
  rowsEl.replaceChildren(...out);
}

/** A dot on server songs kept on this computer, an arrow while one downloads. */
export function offlineMark(id: number): HTMLElement | null {
  const s = store.remote.get(id);
  if (!s || s === "remote") return null;
  return s === "downloading" ? h("span", { class: "offline-mark", title: "Downloading to this computer" }, "↓") : h("span", { class: "offline-mark", title: "On this computer" }, "●");
}

/** Rows can be dragged into a new order in the queue and editable playlists, unless a column sort hides the real order. */
function canReorder(): boolean {
  return !store.sort && (store.view.kind === "queue" || (store.view.kind === "playlist" && canEdit(store.currentPlaylist)));
}

/** The visible row the dragged rows would land before (the row count means after the last), or null outside a reorder. */
function dropTarget(e: DragEvent): number | null {
  if (!dragging || !canReorder()) return null;
  const y = e.clientY - spacer.getBoundingClientRect().top;
  return Math.max(0, Math.min(store.visible.length, Math.round(y / rowH())));
}

function onReorderOver(e: DragEvent) {
  const i = dropTarget(e);
  if (i === null) return;
  e.preventDefault();
  if (e.dataTransfer) e.dataTransfer.dropEffect = "move";
  dropLine.style.display = "block";
  dropLine.style.transform = `translateY(${i * rowH() - 1}px)`;
  // Scroll while dragging near the top or bottom edge.
  const box = scroller.getBoundingClientRect();
  if (e.clientY < box.top + 30) scroller.scrollTop -= rowH();
  else if (e.clientY > box.bottom - 30) scroller.scrollTop += rowH();
}

/**
 * Move the rows at `from` (positions in `viewIds`) before visible row `row`,
 * in the queue or the open playlist, and keep them selected.
 */
async function reorder(from: number[], row: number) {
  const src = store.visibleSource;
  // With a search on, the end of the visible rows isn't the end of the list.
  const to = row < src.length ? src[row] : src.length ? src[src.length - 1] + 1 : 0;
  const { out, at } = moveItems(store.viewIds, from, to);
  if (out.every((id, i) => id === store.viewIds[i])) return;
  if (store.view.kind === "queue") {
    await api.moveInQueue(from, to);
  } else {
    const pl = store.currentPlaylist;
    if (!pl || !canEdit(pl)) return;
    await api.setPlaylistTracks(pl.id, out);
  }
  // Show the new order now; the queue's own update arrives with the same order.
  store.viewIds = out;
  store.viewVersion++;
  store.recompute("keepAll");
  store.selection.clear();
  store.visibleSource.forEach((s, i) => {
    if (s >= at && s < at + from.length) store.selection.add(i);
  });
  store.emit("selection");
}

/** Columns whose names jump to that artist or album when clicked. */
const LINKED = new Set<string>(["artist", "albumArtist", "album"]);

/** A pending jump, cancelled if the click turns into a double-click (play). */
let goTimer = 0;

/**
 * Pressing an artist or album name jumps there. It runs on mousedown, not
 * click: selecting the row redraws it, so a click event wouldn't reach the
 * name anymore.
 */
function onLinkPress(e: MouseEvent, i: number) {
  if (e.detail > 1) {
    clearTimeout(goTimer);
    return;
  }
  const link = (e.target as HTMLElement).closest<HTMLElement>(".tl-link");
  if (!link || e.button !== 0 || modKey(e) || e.shiftKey) return;
  const t = store.visible[i];
  if (!t) return;
  const artist = artistOf(t);
  const filters = link.dataset.go === "album" ? { artist, album: t.album } : { artist };
  clearTimeout(goTimer);
  goTimer = window.setTimeout(() => void store.showFiltered(filters), 250);
}

function rowIndex(e: Event): number {
  const row = (e.target as HTMLElement).closest<HTMLElement>(".tl-row");
  return row ? Number(row.dataset.index) : -1;
}

/** Keyboard focus row; `store.anchor` is the fixed end of a shift-range. */
let cursor = -1;

function select(i: number, toggle: boolean, range: boolean) {
  const sel = store.selection;
  cursor = i;
  if (range && store.anchor >= 0) {
    if (!toggle) sel.clear();
    const [a, b] = [Math.min(store.anchor, i), Math.max(store.anchor, i)];
    for (let k = a; k <= b; k++) sel.add(k);
  } else if (toggle) {
    sel.has(i) ? sel.delete(i) : sel.add(i);
    store.anchor = i;
  } else {
    sel.clear();
    sel.add(i);
    store.anchor = i;
  }
  store.emit("selection");
}

async function onRowMouseDown(e: MouseEvent) {
  const i = rowIndex(e);
  if (i < 0) return;
  const starEl = e.target as HTMLElement;
  const star = starEl.dataset.star;
  if (star && e.button === 0) {
    const t = store.visible[i];
    // The left half of a star gives a half-star (server songs only have whole stars). Clicking the current rating clears it.
    const box = starEl.getBoundingClientRect();
    const half = !store.remote.has(t.id) && e.clientX < box.left + box.width / 2 ? 1 : 0;
    const picked = Number(star) * 2 - half;
    const rating = picked === t.rating ? 0 : picked;
    const ids = store.selection.has(i) ? store.selectedIds() : [t.id];
    await run(() => setRating(ids, rating));
    return;
  }
  if (starEl.dataset.love !== undefined && e.button === 0) {
    // Like stars: clicking a selected row's heart sets all selected rows to the opposite of this one.
    const t = store.visible[i];
    const ids = store.selection.has(i) ? store.selectedIds() : [t.id];
    await run(() => setLoved(ids, !t.loved));
    return;
  }
  onLinkPress(e, i);
  if (e.button === 2 && store.selection.has(i)) return;
  // Keep a multi-selection intact when starting a drag.
  if (e.button === 0 && store.selection.has(i) && !modKey(e) && !e.shiftKey) {
    rowsEl.addEventListener("mouseup", () => select(i, false, false), { once: true });
    return;
  }
  select(i, modKey(e), e.shiftKey);
}

function onKey(e: KeyboardEvent) {
  const n = store.visible.length;
  if (!n) return;
  const cur = cursor < n ? cursor : -1;
  const move = (to: number) => {
    to = Math.max(0, Math.min(n - 1, to));
    select(to, false, e.shiftKey);
    ensureVisible(to);
  };
  const page = Math.max(1, Math.floor((scroller.clientHeight - hOverlayPad) / rowH()) - 1);
  switch (e.key) {
    case "ArrowDown":
      move(cur + 1);
      break;
    case "ArrowUp":
      move(cur - 1);
      break;
    case "PageDown":
      move(cur + page);
      break;
    case "PageUp":
      move(cur - page);
      break;
    case "Home":
      move(0);
      break;
    case "End":
      move(n - 1);
      break;
    case "Enter":
      if (cur >= 0) store.playVisible(cur);
      break;
    case "Delete":
    case "Backspace":
      removeSelected();
      break;
    case "a":
      if (!modKey(e)) return;
      store.visible.forEach((_, i) => store.selection.add(i));
      store.emit("selection");
      break;
    default:
      return;
  }
  e.preventDefault();
}

function ensureVisible(i: number) {
  const top = i * rowH();
  if (top < scroller.scrollTop) scroller.scrollTop = top;
  else if (top + rowH() + hOverlayPad > scroller.scrollTop + scroller.clientHeight) {
    scroller.scrollTop = top + rowH() + hOverlayPad - scroller.clientHeight;
  }
}

/** Scroll to and select the playing track (or playing album in Covers), if in the current view. */
export function revealPlaying() {
  if (isCoversActive()) {
    coversControl.revealPlaying();
    return;
  }
  const id = store.tick.trackId;
  const i = store.visible.findIndex((t) => t.id === id);
  if (i < 0) return;
  select(i, false, false);
  scroller.scrollTop = Math.max(0, i * rowH() - scroller.clientHeight / 2);
  savedScrollTop = scroller.scrollTop;
  scroller.focus();
}
