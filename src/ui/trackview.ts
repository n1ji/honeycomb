import { Filters, store } from "../store";
import { albumTitle, CoverSort, parseCoverSort } from "./coverslib";
import { saveSetting } from "./layout";

export type TrackView = "list" | "covers";

const TRACK_VIEW_KEY = "layout.trackView";
const COVERS_SORT_KEY = "layout.coversSort";

export interface DrillSnapshot {
  albumTitle: string;
  filters: Filters;
  search: string;
  scrollTop: number;
  selectedKeys: Set<string>;
  anchorKey: string | null;
  cursorKey: string | null;
}

let drill: DrillSnapshot | null = null;
/** Temporary list view after a jump to a specific album (store.showFiltered with album). */
let listJump = false;

const viewListeners = new Set<(sync: boolean) => void>();
const sortListeners = new Set<() => void>();
const summaryListeners = new Set<(albumCount: number | null) => void>();

/** Filled in by covers.ts, tracklist.ts and browser.ts to avoid circular imports. */
export const coversControl = {
  revealPlaying: () => {},
  playIds: (): number[] => [],
  setPendingRestore: (_snap: DrillSnapshot) => {},
  focus: () => {},
};

export const tracklistControl = {
  focus: () => {},
};

export const toolbarControl = {
  setSearch: (_value: string) => {},
};

function copyFilters(f: Filters): Filters {
  return {
    genre: f.genre ? [...f.genre] : null,
    artist: f.artist ? [...f.artist] : null,
    album: f.album ? [...f.album] : null,
  };
}

function emitView(sync: boolean) {
  viewListeners.forEach((fn) => fn(sync));
}

export function onTrackViewChange(fn: (sync: boolean) => void) {
  viewListeners.add(fn);
}

export function onCoversSortChange(fn: () => void) {
  sortListeners.add(fn);
}

export function onCoversSummary(fn: (albumCount: number | null) => void) {
  summaryListeners.add(fn);
}

export function notifyCoversSummary(albumCount: number | null) {
  summaryListeners.forEach((fn) => fn(albumCount));
}

export function savedTrackView(): TrackView {
  return store.settings[TRACK_VIEW_KEY] === "covers" ? "covers" : "list";
}

export function isCoversActive(): boolean {
  return store.view.kind !== "queue" && savedTrackView() === "covers" && drill === null && !listJump;
}

export function activeDrill(): DrillSnapshot | null {
  return drill;
}

export function coversSort(): CoverSort {
  return parseCoverSort(store.settings[COVERS_SORT_KEY]);
}

export async function setCoversSort(sort: CoverSort) {
  if (coversSort() === sort) return;
  const saving = saveSetting(COVERS_SORT_KEY, sort);
  sortListeners.forEach((fn) => fn());
  await saving;
}

export async function setTrackView(next: TrackView) {
  if (next === "list") {
    const changed = drill !== null || listJump || savedTrackView() !== "list";
    drill = null;
    listJump = false;
    const saving = savedTrackView() !== "list" ? saveSetting(TRACK_VIEW_KEY, "list") : null;
    if (changed) {
      emitView(true);
      notifyCoversSummary(null);
    }
    if (saving) await saving;
    return;
  }
  if (store.view.kind === "queue") return;
  if (drill) {
    if (store.search === drill.search) {
      closeDrill();
    } else {
      const prevFilters = copyFilters(drill.filters);
      drill = null;
      listJump = false;
      emitView(false);
      store.filters = prevFilters;
      store.recompute();
      coversControl.focus();
    }
    return;
  }
  const changed = listJump || savedTrackView() !== "covers";
  listJump = false;
  const saving = savedTrackView() !== "covers" ? saveSetting(TRACK_VIEW_KEY, "covers") : null;
  if (changed) emitView(true);
  if (saving) await saving;
}

export function openDrill(
  album: { artist: string; title: string },
  snap: { scrollTop: number; selectedKeys: Set<string>; anchorKey: string | null; cursorKey: string | null },
) {
  drill = {
    albumTitle: albumTitle(album),
    filters: copyFilters(store.filters),
    search: store.search,
    scrollTop: snap.scrollTop,
    selectedKeys: snap.selectedKeys,
    anchorKey: snap.anchorKey,
    cursorKey: snap.cursorKey,
  };
  listJump = false;
  emitView(false);
  notifyCoversSummary(null);
  store.filters = {
    genre: drill.filters.genre ? [...drill.filters.genre] : null,
    artist: [album.artist],
    album: [album.title],
  };
  store.recompute();
  tracklistControl.focus();
}

export function closeDrill() {
  const snap = drill;
  if (!snap) return;
  drill = null;
  listJump = false;
  store.filters = copyFilters(snap.filters);
  store.search = snap.search;
  toolbarControl.setSearch(snap.search);
  coversControl.setPendingRestore(snap);
  emitView(false);
  store.recompute();
  coversControl.focus();
}

store.on("view", () => {
  drill = null;
  listJump = false;
  emitView(false);
});

store.on("filter", () => {
  drill = null;
  listJump = false;
  emitView(false);
});

store.on("jump", () => {
  drill = null;
  listJump = store.filters.album !== null;
  emitView(false);
  if (listJump) notifyCoversSummary(null);
});
