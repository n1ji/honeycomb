import { api, artUrl, Track } from "../api";
import { store } from "../store";
import { $, h, modKey } from "../util";
import { openTrackMenu, run } from "./actions";
import {
  albumKey,
  albumTitle,
  applySelection,
  artistName,
  CoverAlbum,
  coversEmptyText,
  CoverSort,
  emptySelection,
  GridNavKey,
  GridSelection,
  groupAlbums,
  moveCursor,
  remapSelection,
  selectAll,
  sortAlbums,
} from "./coverslib";
import { mode } from "./mode";
import { albumMark, cover, offlineState, tile } from "./tiles";
import {
  activeDrill,
  closeDrill,
  coversControl,
  coversSort,
  DrillSnapshot,
  isCoversActive,
  notifyCoversSummary,
  onCoversSortChange,
  onTrackViewChange,
  openDrill,
} from "./trackview";
import { vgrid } from "./vgrid";

const DRAG_TYPE = "application/x-honeycomb-tracks";

const NAV_KEYS = new Set<string>(["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Home", "End", "PageUp", "PageDown"]);

function tileIndex(e: Event): number {
  const el = e.target instanceof Element ? e.target.closest<HTMLElement>(".cv-tile") : null;
  return el ? Number(el.dataset.index) : -1;
}

export function mountCovers() {
  const root = $("#covers");

  let unsorted: CoverAlbum[] = [];
  let albums: CoverAlbum[] = [];
  let sel: GridSelection = emptySelection();
  let lastVisibleRef: Track[] | null = null;
  let lastTracksVersion = -1;
  let lastSort: CoverSort = coversSort();
  let lastDensity = store.settings.density || "normal";
  let lastTickId: number | null = null;
  let lastPlayingKey: string | null = null;
  let dirty = true;
  let pendingReset = true;
  let pendingRestore: DrillSnapshot | null = null;
  let savedScrollTop = 0;
  let pendingSingle: number | null = null;
  let remoteTimer = 0;

  const isVisible = () => mode() === "advanced" && isCoversActive();

  const playingAlbumKey = (): string | null => {
    const t = store.nowPlaying;
    return t ? albumKey(t) : null;
  };

  const tileMetrics = () =>
    store.settings.density === "compact"
      ? { min: 132, extra: 44, gap: 10 }
      : { min: 156, extra: 48, gap: 12 };

  const sigOf = (i: number): string => {
    const a = albums[i];
    if (!a) return "";
    const art = a.artId !== null ? artUrl(a.artId) : "";
    return `${a.key}\u0001${a.title}\u0001${a.artist}\u0001${a.year ?? ""}\u0001${art}\u0001${offlineState(a.ids)}`;
  };

  const updateNode = (i: number, node: HTMLElement) => {
    const a = albums[i];
    const selected = sel.selected.has(i);
    node.dataset.index = String(i);
    node.id = `cover-opt-${i}`;
    node.setAttribute("aria-posinset", String(i + 1));
    node.setAttribute("aria-setsize", String(albums.length));
    node.setAttribute("aria-selected", String(selected));
    node.classList.toggle("selected", selected);
    node.classList.toggle("focused", i === sel.cursor);
    node.classList.toggle("playing", a !== undefined && a.key === lastPlayingKey);
  };

  const syncActiveDescendant = () => {
    if (sel.cursor >= 0 && sel.cursor < albums.length && grid.getLive(sel.cursor)) {
      grid.el.setAttribute("aria-activedescendant", `cover-opt-${sel.cursor}`);
    } else {
      grid.el.removeAttribute("aria-activedescendant");
    }
  };

  const updateSelectionUI = () => {
    grid.eachLive((i, node) => {
      const selected = sel.selected.has(i);
      node.classList.toggle("selected", selected);
      node.setAttribute("aria-selected", String(selected));
      node.classList.toggle("focused", i === sel.cursor);
    });
    syncActiveDescendant();
  };

  const selectedAlbumsInOrder = (): CoverAlbum[] => {
    const out: CoverAlbum[] = [];
    for (const i of [...sel.selected].sort((a, b) => a - b)) {
      const a = albums[i];
      if (a) out.push(a);
    }
    return out;
  };

  const openAlbumAt = (i: number) => {
    const a = albums[i];
    if (!a) return;
    const selectedKeys = new Set<string>();
    for (const idx of sel.selected) {
      const item = albums[idx];
      if (item) selectedKeys.add(item.key);
    }
    const anchorKey = sel.anchor >= 0 && sel.anchor < albums.length ? albums[sel.anchor].key : null;
    const cursorKey = sel.cursor >= 0 && sel.cursor < albums.length ? albums[sel.cursor].key : null;
    openDrill(a, { scrollTop: grid.el.scrollTop, selectedKeys, anchorKey, cursorKey });
  };

  const emptyMessage = () =>
    coversEmptyText({
      viewKind: store.view.kind,
      playlistKind: store.currentPlaylist?.kind,
      totalTracks: store.tracks.size,
      viewTrackCount: store.viewIds.length,
      search: store.search,
      hasFilters: Boolean(store.filters.genre || store.filters.artist || store.filters.album),
      hasHiddenLibraries: store.hiddenLibraries().size > 0,
    });

  const grid = vgrid({
    tile: tileMetrics,
    count: () => albums.length,
    sig: sigOf,
    empty: emptyMessage,
    render: (i) => {
      const a = albums[i];
      const title = albumTitle(a);
      const artist = artistName(a.artist);
      const sub = h(
        "div",
        { class: "ln-tile-sub cv-sub" },
        h("span", { class: "cv-artist" }, artist),
        a.year ? h("span", { class: "cv-year" }, String(a.year)) : null,
      );
      const el = tile({
        art: cover(a.artId, title),
        title,
        sub,
        tooltip: a.year ? `${title} — ${artist} (${a.year})` : `${title} — ${artist}`,
        cls: "cv-tile",
        mark: albumMark(a.ids),
        playing: a.key === lastPlayingKey,
        play: () => {
          const cur = albums[Number(el.dataset.index)];
          if (cur) void run(() => api.load(cur.ids, 0));
        },
        playFocusable: false,
      });
      el.setAttribute("role", "option");
      el.setAttribute("aria-label", a.year ? `${title}, ${artist}, ${a.year}` : `${title}, ${artist}`);
      el.draggable = true;
      updateNode(i, el);
      return el;
    },
    onRender: () => {
      if (dirty && isVisible()) {
        syncNow();
        return;
      }
      syncActiveDescendant();
    },
  });

  grid.el.setAttribute("role", "listbox");
  grid.el.setAttribute("aria-label", "Albums");
  grid.el.setAttribute("aria-multiselectable", "true");
  grid.spacer.setAttribute("role", "presentation");
  root.append(grid.el);

  const syncNow = () => {
    if (!isVisible()) return;
    clearTimeout(remoteTimer);

    const prevSelKeys = new Set<string>();
    for (const i of sel.selected) {
      const a = albums[i];
      if (a) prevSelKeys.add(a.key);
    }
    const prevAnchorKey = sel.anchor >= 0 && sel.anchor < albums.length ? albums[sel.anchor].key : null;
    const prevCursorKey = sel.cursor >= 0 && sel.cursor < albums.length ? albums[sel.cursor].key : null;

    const visibleChanged = store.visible !== lastVisibleRef || store.tracksVersion !== lastTracksVersion;
    const sort = coversSort();
    const sortChanged = sort !== lastSort;
    const density = store.settings.density || "normal";
    const densityChanged = density !== lastDensity;

    if (visibleChanged) {
      unsorted = groupAlbums(store.visible);
      lastVisibleRef = store.visible;
      lastTracksVersion = store.tracksVersion;
    }
    if (visibleChanged || sortChanged) {
      albums = sortAlbums(unsorted, sort);
      lastSort = sort;
    }
    lastDensity = density;
    lastTickId = store.tick.trackId;
    lastPlayingKey = playingAlbumKey();

    let targetTop: number | undefined;
    if (pendingRestore) {
      const snap = pendingRestore;
      pendingRestore = null;
      pendingReset = false;
      sel = remapSelection(snap.selectedKeys, snap.anchorKey, snap.cursorKey, albums.map((a) => a.key));
      targetTop = snap.scrollTop;
      savedScrollTop = snap.scrollTop;
    } else if (pendingReset) {
      pendingReset = false;
      sel = emptySelection();
      targetTop = 0;
      savedScrollTop = 0;
    } else {
      if (visibleChanged || sortChanged) {
        sel = remapSelection(prevSelKeys, prevAnchorKey, prevCursorKey, albums.map((a) => a.key));
      }
      if (sortChanged) {
        targetTop = 0;
        savedScrollTop = 0;
      } else if (grid.el.scrollTop !== savedScrollTop) {
        targetTop = savedScrollTop;
      }
    }

    notifyCoversSummary(albums.length);
    if (!grid.el.clientHeight || !grid.spacer.clientWidth) {
      dirty = true;
      return;
    }
    const needsPatch = dirty || visibleChanged || sortChanged || densityChanged || targetTop !== undefined;
    dirty = false;
    if (needsPatch) {
      grid.patch(updateNode, targetTop);
      savedScrollTop = grid.el.scrollTop;
    } else {
      grid.eachLive(updateNode);
    }
    syncActiveDescendant();
  };

  // ---------- pointer, drag, menu and keyboard ----------

  grid.el.addEventListener(
    "scroll",
    () => {
      if (isVisible() && !root.hidden) savedScrollTop = grid.el.scrollTop;
    },
    { passive: true },
  );

  grid.el.addEventListener("mousedown", (e) => {
    if (e.button !== 0) return;
    if ((e.target as HTMLElement).closest(".ln-tile-play")) return;
    const i = tileIndex(e);
    if (i < 0) return;
    grid.el.focus({ preventScroll: true });
    // Keep a multi-selection intact if the user starts dragging a selected tile.
    if (!modKey(e) && !e.shiftKey && sel.selected.has(i)) {
      pendingSingle = i;
      return;
    }
    pendingSingle = null;
    sel = applySelection(sel, i, albums.length, { toggle: modKey(e), range: e.shiftKey });
    updateSelectionUI();
  });

  grid.el.addEventListener("click", (e) => {
    if ((e.target as HTMLElement).closest(".ln-tile-play")) return;
    const i = tileIndex(e);
    if (i >= 0) {
      if (pendingSingle === i) {
        pendingSingle = null;
        sel = applySelection(sel, i, albums.length);
        updateSelectionUI();
      }
      return;
    }
    pendingSingle = null;
    const box = grid.el.getBoundingClientRect();
    // Ignore clicks on the scrollbar track.
    if (e.clientX <= box.left + grid.el.clientWidth && e.clientY <= box.top + grid.el.clientHeight) {
      if (sel.selected.size || sel.cursor >= 0 || sel.anchor >= 0) {
        sel = emptySelection();
        updateSelectionUI();
      }
      grid.el.focus({ preventScroll: true });
    }
  });

  grid.el.addEventListener("dblclick", (e) => {
    if (modKey(e) || e.shiftKey) return;
    if ((e.target as HTMLElement).closest(".ln-tile-play")) return;
    const i = tileIndex(e);
    if (i < 0) return;
    pendingSingle = null;
    openAlbumAt(i);
  });

  grid.el.addEventListener("contextmenu", (e) => {
    const i = tileIndex(e);
    if (i < 0) return;
    e.preventDefault();
    pendingSingle = null;
    if (!sel.selected.has(i)) {
      sel = applySelection(sel, i, albums.length);
      updateSelectionUI();
    }
    const picked = selectedAlbumsInOrder();
    if (!picked.length) return;
    const ids = picked.flatMap((a) => a.ids);
    const pick = { artists: [], albums: picked.map((a) => ({ artist: a.artist, album: a.title })) };
    openTrackMenu(e.clientX, e.clientY, ids, pick);
  });

  grid.el.addEventListener("dragstart", (e) => {
    pendingSingle = null;
    if ((e.target as HTMLElement).closest(".ln-tile-play")) {
      e.preventDefault();
      return;
    }
    const i = tileIndex(e);
    if (i < 0 || !e.dataTransfer) return;
    if (!sel.selected.has(i)) {
      sel = applySelection(sel, i, albums.length);
      updateSelectionUI();
    }
    const ids = selectedAlbumsInOrder().flatMap((a) => a.ids);
    if (!ids.length) {
      e.preventDefault();
      return;
    }
    e.dataTransfer.setData(DRAG_TYPE, JSON.stringify(ids));
    e.dataTransfer.effectAllowed = "copy";
  });

  grid.el.addEventListener("keydown", (e) => {
    if (!albums.length) return;
    if (NAV_KEYS.has(e.key)) {
      e.preventDefault();
      const next = moveCursor(sel.cursor, e.key as GridNavKey, albums.length, grid.cols(), grid.pageRows());
      if (next < 0) return;
      if (e.shiftKey) {
        const base = sel.anchor >= 0 && sel.anchor < albums.length ? sel : { ...sel, anchor: sel.cursor >= 0 ? sel.cursor : next };
        sel = applySelection(base, next, albums.length, { range: true });
      } else {
        sel = applySelection(sel, next, albums.length);
      }
      grid.scrollToIndex(next, "nearest");
      savedScrollTop = grid.el.scrollTop;
      updateSelectionUI();
      return;
    }
    if (e.key === "Enter") {
      const target = sel.cursor >= 0 && sel.cursor < albums.length ? sel.cursor : sel.selected.size === 1 ? [...sel.selected][0] : -1;
      if (target >= 0) {
        e.preventDefault();
        openAlbumAt(target);
      }
      return;
    }
    if (modKey(e) && !e.altKey && e.key.toLowerCase() === "a") {
      e.preventDefault();
      sel = selectAll(albums.length, sel);
      updateSelectionUI();
    }
  });

  // Capturing so an open menu or dialog handles Escape first.
  window.addEventListener(
    "keydown",
    (e) => {
      if (e.key !== "Escape" || mode() !== "advanced" || !activeDrill()) return;
      const target = e.target as HTMLElement;
      if (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.tagName === "SELECT") return;
      if (document.querySelector(".backdrop, .menu")) return;
      e.preventDefault();
      closeDrill();
    },
    true,
  );

  // ---------- store and view synchronization ----------

  const applyVisibility = (sync: boolean) => {
    const show = isCoversActive();
    if (!show && !root.hidden && mode() === "advanced") {
      savedScrollTop = grid.el.scrollTop;
    }
    root.hidden = !show;
    if (show && sync && mode() === "advanced") syncNow();
  };

  onTrackViewChange(applyVisibility);

  onCoversSortChange(() => {
    if (!isVisible()) {
      dirty = true;
      return;
    }
    syncNow();
  });

  store.on("visible", () => {
    if (!isVisible()) {
      dirty = true;
      if (store.listReset) pendingReset = true;
      return;
    }
    if (store.listReset) pendingReset = true;
    syncNow();
  });

  store.on("tracks", () => {
    if (!isVisible()) {
      dirty = true;
      return;
    }
    // Coalesce with the visible event from loadTracks/updateTracks; loadRemote emits tracks alone.
    clearTimeout(remoteTimer);
    remoteTimer = window.setTimeout(() => {
      if (isVisible()) grid.patch(updateNode);
    }, 0);
  });

  store.on("settings", () => {
    const density = store.settings.density || "normal";
    if (density === lastDensity) return;
    if (!isVisible()) {
      dirty = true;
      return;
    }
    syncNow();
  });

  store.on("mode", () => {
    if (isVisible()) syncNow();
  });

  store.on("tick", () => {
    if (!isVisible()) return;
    if (store.tick.trackId === lastTickId) return;
    lastTickId = store.tick.trackId;
    const nextKey = playingAlbumKey();
    if (nextKey === lastPlayingKey) return;
    lastPlayingKey = nextKey;
    grid.eachLive((i, node) => {
      const a = albums[i];
      node.classList.toggle("playing", a !== undefined && a.key === lastPlayingKey);
    });
  });

  // ---------- external hooks ----------

  coversControl.setPendingRestore = (snap) => {
    pendingRestore = snap;
  };

  coversControl.focus = () => {
    if (isVisible()) grid.el.focus({ preventScroll: true });
  };

  coversControl.playIds = () => {
    if (dirty && isVisible()) syncNow();
    const picked = selectedAlbumsInOrder();
    const list = picked.length ? picked : albums;
    return list.flatMap((a) => a.ids);
  };

  coversControl.revealPlaying = () => {
    if (!isVisible()) return;
    if (dirty) syncNow();
    const key = playingAlbumKey();
    if (!key) return;
    const i = albums.findIndex((a) => a.key === key);
    if (i < 0) return;
    sel = applySelection(sel, i, albums.length);
    grid.scrollToIndex(i, "center");
    savedScrollTop = grid.el.scrollTop;
    updateSelectionUI();
    grid.el.focus({ preventScroll: true });
  };

  applyVisibility(false);
}
