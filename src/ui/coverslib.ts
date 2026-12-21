import type { Track } from "../api";
import { artistOf, collator } from "../track";

export type CoverTrack = Pick<
  Track,
  "id" | "title" | "artist" | "albumArtist" | "album" | "year" | "trackNo" | "discNo" | "duration" | "dateAdded" | "hasArt"
>;

export interface CoverAlbum {
  key: string;
  title: string;
  artist: string;
  year: number | null;
  /** Track ids from the current view, in disc and track order. */
  ids: number[];
  artId: number | null;
  added: number;
  duration: number;
}

export const COVER_SORTS = {
  artist: "Artist",
  album: "Album",
  year: "Year",
  added: "Recently added",
} as const;

export type CoverSort = keyof typeof COVER_SORTS;

export function parseCoverSort(raw: string | undefined): CoverSort {
  return raw && raw in COVER_SORTS ? (raw as CoverSort) : "artist";
}

export const albumKey = (t: Pick<Track, "album" | "artist" | "albumArtist">) => `${t.album}\u0000${artistOf(t)}`;
export const albumTitle = (a: { title: string }) => a.title || "Unknown album";
export const artistName = (name: string) => name || "Unknown artist";

function compareAlbumTrack(a: CoverTrack, b: CoverTrack): number {
  return (
    (a.discNo ?? 0) - (b.discNo ?? 0) ||
    (a.trackNo ?? 0) - (b.trackNo ?? 0) ||
    collator.compare(a.title, b.title) ||
    a.id - b.id
  );
}

/** Group tracks into albums by albumKey in one pass, keeping each album's songs in disc and track order. */
export function groupAlbums(tracks: readonly CoverTrack[]): CoverAlbum[] {
  interface Bucket {
    album: CoverAlbum;
    tracks: CoverTrack[];
    last: CoverTrack;
    sorted: boolean;
  }
  const byKey = new Map<string, Bucket>();
  const buckets: Bucket[] = [];
  for (let i = 0; i < tracks.length; i++) {
    const t = tracks[i];
    const key = albumKey(t);
    let b = byKey.get(key);
    if (!b) {
      const album: CoverAlbum = {
        key,
        title: t.album,
        artist: artistOf(t),
        year: t.year || null,
        ids: [t.id],
        artId: t.hasArt ? t.id : null,
        added: t.dateAdded,
        duration: t.duration,
      };
      b = { album, tracks: [t], last: t, sorted: true };
      byKey.set(key, b);
      buckets.push(b);
    } else {
      const a = b.album;
      if (b.sorted && compareAlbumTrack(b.last, t) > 0) b.sorted = false;
      b.last = t;
      b.tracks.push(t);
      a.ids.push(t.id);
      a.duration += t.duration;
      if (t.dateAdded > a.added) a.added = t.dateAdded;
      if (a.year === null && t.year) a.year = t.year;
      if (a.artId === null && t.hasArt) a.artId = t.id;
    }
  }
  const out: CoverAlbum[] = new Array(buckets.length);
  for (let i = 0; i < buckets.length; i++) {
    const b = buckets[i];
    const a = b.album;
    if (!b.sorted) {
      b.tracks.sort(compareAlbumTrack);
      a.ids = b.tracks.map((t) => t.id);
      a.year = null;
      a.artId = null;
      for (let j = 0; j < b.tracks.length; j++) {
        const t = b.tracks[j];
        if (a.year === null && t.year) a.year = t.year;
        if (a.artId === null && t.hasArt) a.artId = t.id;
      }
    }
    out[i] = a;
  }
  return out;
}

function textRanks(values: string[]): Map<string, number> {
  const distinct = [...new Set(values)].filter((v) => v !== "").sort(collator.compare);
  const out = new Map<string, number>();
  let rank = 0;
  for (let i = 0; i < distinct.length; i++) {
    if (i > 0 && collator.compare(distinct[i - 1], distinct[i]) !== 0) rank++;
    out.set(distinct[i], rank);
  }
  return out;
}

function cmpRank(a: number, b: number): number {
  if (a === b) return 0;
  return a < b ? -1 : 1;
}

function cmpYearAsc(a: number | null, b: number | null): number {
  if (a === b) return 0;
  if (a === null) return 1;
  if (b === null) return -1;
  return a - b;
}

function cmpYearDesc(a: number | null, b: number | null): number {
  if (a === b) return 0;
  if (a === null) return 1;
  if (b === null) return -1;
  return b - a;
}

function cmpKey(a: CoverAlbum, b: CoverAlbum): number {
  return a.key < b.key ? -1 : a.key > b.key ? 1 : 0;
}

/** Return a new array of albums in `sort` order. Empty names and unknown years always go last. */
export function sortAlbums(albums: readonly CoverAlbum[], sort: CoverSort): CoverAlbum[] {
  const artistRank = textRanks(albums.map((a) => a.artist));
  const titleRank = textRanks(albums.map((a) => a.title));
  const ar = (a: CoverAlbum) => artistRank.get(a.artist) ?? Infinity;
  const tr = (a: CoverAlbum) => titleRank.get(a.title) ?? Infinity;

  const out = [...albums];
  switch (sort) {
    case "artist":
      out.sort((a, b) => cmpRank(ar(a), ar(b)) || cmpYearAsc(a.year, b.year) || cmpRank(tr(a), tr(b)) || cmpKey(a, b));
      break;
    case "album":
      out.sort((a, b) => cmpRank(tr(a), tr(b)) || cmpRank(ar(a), ar(b)) || cmpYearAsc(a.year, b.year) || cmpKey(a, b));
      break;
    case "year":
      out.sort((a, b) => cmpYearDesc(a.year, b.year) || cmpRank(ar(a), ar(b)) || cmpRank(tr(a), tr(b)) || cmpKey(a, b));
      break;
    case "added":
      out.sort((a, b) => b.added - a.added || cmpRank(ar(a), ar(b)) || cmpRank(tr(a), tr(b)) || cmpKey(a, b));
      break;
  }
  return out;
}

export interface GridSelection {
  selected: Set<number>;
  anchor: number;
  cursor: number;
}

export function emptySelection(): GridSelection {
  return { selected: new Set(), anchor: -1, cursor: -1 };
}

export function applySelection(
  state: GridSelection,
  index: number,
  count: number,
  opts: { toggle?: boolean; range?: boolean } = {},
): GridSelection {
  if (count <= 0 || index < 0 || index >= count) return state;
  const toggle = Boolean(opts.toggle);
  const range = Boolean(opts.range);
  if (range && state.anchor >= 0 && state.anchor < count) {
    const selected = toggle ? new Set(state.selected) : new Set<number>();
    const lo = Math.min(state.anchor, index);
    const hi = Math.max(state.anchor, index);
    for (let i = lo; i <= hi; i++) selected.add(i);
    return { selected, anchor: state.anchor, cursor: index };
  }
  if (toggle) {
    const selected = new Set(state.selected);
    if (selected.has(index)) selected.delete(index);
    else selected.add(index);
    return { selected, anchor: index, cursor: index };
  }
  return { selected: new Set([index]), anchor: index, cursor: index };
}

export function selectAll(count: number, state?: GridSelection): GridSelection {
  if (count <= 0) return emptySelection();
  const selected = new Set<number>();
  for (let i = 0; i < count; i++) selected.add(i);
  const cursor = state && state.cursor >= 0 && state.cursor < count ? state.cursor : 0;
  const anchor = state && state.anchor >= 0 && state.anchor < count ? state.anchor : 0;
  return { selected, anchor, cursor };
}

/** Preserve selection, anchor and cursor across reloads by matching album keys. */
export function remapSelection(
  selectedKeys: ReadonlySet<string>,
  anchorKey: string | null,
  cursorKey: string | null,
  nextKeys: readonly string[],
): GridSelection {
  if (!nextKeys.length || (!selectedKeys.size && anchorKey === null && cursorKey === null)) {
    return emptySelection();
  }
  const byKey = new Map<string, number>();
  for (let i = 0; i < nextKeys.length; i++) byKey.set(nextKeys[i], i);
  const selected = new Set<number>();
  for (const k of selectedKeys) {
    const i = byKey.get(k);
    if (i !== undefined) selected.add(i);
  }
  const anchor = anchorKey !== null ? (byKey.get(anchorKey) ?? -1) : -1;
  const cursor = cursorKey !== null ? (byKey.get(cursorKey) ?? -1) : -1;
  return { selected, anchor, cursor };
}

export type GridNavKey = "ArrowLeft" | "ArrowRight" | "ArrowUp" | "ArrowDown" | "Home" | "End" | "PageUp" | "PageDown";

export function moveCursor(cursor: number, key: GridNavKey, count: number, cols: number, pageRows = 1): number {
  if (count <= 0) return -1;
  const c = Math.max(1, Math.floor(cols));
  const page = Math.max(1, Math.floor(pageRows));
  const last = count - 1;
  if (cursor < 0 || cursor > last) {
    return key === "End" ? last : 0;
  }
  const row = Math.floor(cursor / c);
  const col = cursor % c;
  const lastRow = Math.floor(last / c);
  switch (key) {
    case "ArrowLeft":
      return Math.max(0, cursor - 1);
    case "ArrowRight":
      return Math.min(last, cursor + 1);
    case "ArrowUp":
      return row === 0 ? cursor : cursor - c;
    case "ArrowDown":
      return row === lastRow ? cursor : Math.min(last, cursor + c);
    case "PageUp": {
      if (row === 0) return cursor;
      const targetRow = Math.max(0, row - page);
      return targetRow * c + col;
    }
    case "PageDown": {
      if (row === lastRow) return cursor;
      const targetRow = Math.min(lastRow, row + page);
      return Math.min(last, targetRow * c + col);
    }
    case "Home":
      return 0;
    case "End":
      return last;
  }
}

export interface EmptyContext {
  viewKind: "library" | "inbox" | "queue" | "playlist";
  playlistKind?: "manual" | "smart";
  totalTracks: number;
  viewTrackCount: number;
  search: string;
  hasFilters: boolean;
  hasHiddenLibraries?: boolean;
}

export function coversEmptyText(ctx: EmptyContext): string {
  const q = ctx.search.trim();
  if (ctx.viewKind === "library" && ctx.totalTracks === 0) {
    return "Your library is empty. Open Settings (⚙) and add a music folder.";
  }
  if (ctx.viewKind === "playlist" && ctx.viewTrackCount === 0) {
    return ctx.playlistKind === "smart"
      ? "No songs match this playlist's rules right now."
      : "This playlist is empty. Right-click a song or an album and choose Add to playlist.";
  }
  if (ctx.viewKind === "inbox" && ctx.viewTrackCount === 0) {
    return "Your Inbox is empty.";
  }
  if (q) return `No albums match “${q}”.`;
  if (ctx.hasFilters) return "No albums match the current filters.";
  if (ctx.viewKind === "library" && ctx.hasHiddenLibraries) {
    return "All libraries are hidden.";
  }
  return "No albums yet.";
}
