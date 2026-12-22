import { api, Playlist, QueueState, RemoteQueue, RemoteState, Server, setQueueActionHook, Signal, Tick, Track } from "./api";
import { QueueNote, QueueNoteStore } from "./queuenotes";
import { artistOf, collator } from "./track";

export { artistOf, collator };

export type View = { kind: "library" } | { kind: "inbox" } | { kind: "queue" } | { kind: "playlist"; id: number };

export type SortKey = keyof Track;

type Keep = "reset" | "keepScroll" | "keepAll";

/** The column browser's picks: one or more values per pane, or null for all. */
export interface Filters {
  genre: string[] | null;
  artist: string[] | null;
  album: string[] | null;
}

/** One value per pane, as the sidebar's artist/album/genre shortcuts use. */
export type GroupFilter = Partial<Record<keyof Filters, string>>;

type Topic = "tracks" | "view" | "filter" | "jump" | "visible" | "selection" | "playlists" | "queue" | "remoteQueue" | "tick" | "signal" | "settings" | "mode";

const REMOTE = "subsonic://";

/** The music folder a file sits in (the deepest one, if they nest), else "local". */
function folderOf(path: string, folders: string[]): string {
  let best = "";
  for (const f of folders) {
    if (f.length <= best.length || !path.startsWith(f)) continue;
    const next = path[f.length];
    if (next === undefined || next === "/" || next === "\\" || f.endsWith("/") || f.endsWith("\\")) best = f;
  }
  return best || "local";
}

class Store {
  tracks = new Map<number, Track>();
  playlists: Playlist[] = [];
  settings: Record<string, string> = {};
  /** Songs on a server, and whether they're kept on this computer. Empty without servers. */
  remote = new Map<number, RemoteState>();
  servers: Server[] = [];
  folders: string[] = [];

  view: View = { kind: "library" };
  /** Track ids that make up the current view, before browser filters and search. */
  viewIds: number[] = [];
  filters: Filters = { genre: null, artist: null, album: null };
  search = "";
  sort: { key: SortKey; desc: boolean } | null = null;

  /** Rows shown in the track list, after filters, search and sort. */
  visible: Track[] = [];
  /** Position of each visible row in viewIds (needed to edit playlists/queue). */
  visibleSource: number[] = [];
  /** Indices into `visible`. */
  selection = new Set<number>();
  anchor = -1;
  /** True when the last recompute replaced the list (scroll back to top). */
  listReset = true;

  /** Bumped whenever track data changes; caches below are keyed on it. */
  tracksVersion = 0;
  /** Like `tracksVersion`, except sound-only updates leave it alone. */
  libraryVersion = 0;
  /** Bumped whenever `viewIds` changes. */
  viewVersion = 0;
  private cache: SortCache | null = null;

  queue: QueueState = { trackIds: [], current: null, shuffle: false, repeat: "off", volume: 0.8, error: null };
  private queueNotes = new QueueNoteStore();
  remoteQueue: RemoteQueue | null = null;
  tick: Tick = { trackId: null, position: 0, duration: 0, playing: false };
  signal: Signal | null = null;

  private subs = new Map<Topic, Set<() => void>>();

  on(topic: Topic, fn: () => void) {
    if (!this.subs.has(topic)) this.subs.set(topic, new Set());
    this.subs.get(topic)!.add(fn);
  }

  emit(topic: Topic) {
    this.subs.get(topic)?.forEach((fn) => fn());
  }

  // ---------- loading ----------

  private loadGen = 0;

  /** Reload the library. `background` keeps the scroll position (used while scanning). */
  async loadTracks(background = false) {
    const gen = ++this.loadGen;
    const list = await api.getTracks();
    // Reloads can overlap (scan progress, scan end, library-changed); an older answer mustn't win.
    if (gen !== this.loadGen) return;
    this.tracks = new Map(list.map((t) => [t.id, t]));
    this.tracksVersion++;
    this.libraryVersion++;
    this.emit("tracks");
    await this.refreshView(background ? "keepScroll" : "reset");
  }

  async loadRemote() {
    const [{ ids, states }, servers, folders] = await Promise.all([api.remoteStates(), api.servers(), api.getFolders()]);
    const same =
      ids.length === this.remote.size &&
      ids.every((id, i) => this.remote.get(id) === states[i]) &&
      JSON.stringify(servers) === JSON.stringify(this.servers) &&
      folders.join("\n") === this.folders.join("\n");
    if (same) return;
    this.remote = new Map(ids.map((id, i) => [id, states[i]]));
    this.servers = servers;
    this.folders = folders;
    this.emit("tracks");
  }

  async loadPlaylists() {
    this.playlists = await api.getPlaylists();
    this.emit("playlists");
  }

  updateTracks(list: Track[], soundOnly = false) {
    for (const t of list) this.tracks.set(t.id, t);
    this.tracksVersion++;
    if (!soundOnly) this.libraryVersion++;
    this.emit("tracks");
    this.recompute("keepAll");
  }

  async removeTracks(ids: number[]) {
    for (const id of ids) this.tracks.delete(id);
    this.tracksVersion++;
    this.libraryVersion++;
    this.emit("tracks");
    await this.refreshView("keepScroll");
  }

  /** Tracks in the library, not counting the Inbox. `shownOnly` leaves out hidden libraries. */
  libraryCount(shownOnly = false): number {
    let n = 0;
    for (const t of this.tracks.values()) if (!t.inbox && (!shownOnly || this.shown(t))) n++;
    return n;
  }

  // ---------- libraries ----------

  /** A server's source id, the music folder's path, or "local" for files outside them. */
  libraryOf(t: Track): string {
    if (!t.path.startsWith(REMOTE)) return folderOf(t.path, this.folders);
    const rest = t.path.slice(REMOTE.length);
    return rest.slice(0, rest.indexOf("/"));
  }

  /** Each music folder, then each server. */
  libraries(): { key: string; name: string; title: string }[] {
    const base = (p: string) => p.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || p;
    const names = this.folders.map(base);
    return [
      ...this.folders.map((f, i) => ({ key: f, name: names.indexOf(names[i]) === names.lastIndexOf(names[i]) ? names[i] : f, title: f })),
      ...this.servers.map((s) => ({ key: String(s.id), name: s.name, title: s.name })),
    ];
  }

  /** False for songs of a library (a music folder, or a server) the user hid. */
  shown(t: Track): boolean {
    const hidden = this.hiddenLibraries();
    return !hidden.size || !hidden.has(this.libraryOf(t));
  }

  hiddenLibraries(): Set<string> {
    const raw = this.settings.hiddenLibraries ?? "";
    if (raw !== this.hiddenRaw) {
      this.hiddenRaw = raw;
      if (!raw) {
        this.hidden = new Set();
      } else if (raw.startsWith("[")) {
        try {
          const parsed = JSON.parse(raw);
          this.hidden = Array.isArray(parsed) ? new Set(parsed.filter((x): x is string => typeof x === "string")) : new Set();
        } catch {
          this.hidden = new Set(raw.split(",").filter(Boolean));
        }
      } else {
        this.hidden = new Set(raw.split(",").filter(Boolean));
      }
    }
    return this.hidden;
  }
  private hiddenRaw = "";
  private hidden = new Set<string>();

  async setLibraryShown(key: string, show: boolean) {
    const next = new Set(this.hiddenLibraries());
    if (show) next.delete(key);
    else next.add(key);
    const value = next.size ? JSON.stringify([...next]) : "";
    this.settings.hiddenLibraries = value;
    await api.setSetting("hiddenLibraries", value);
    this.filters = { genre: null, artist: null, album: null };
    this.emit("filter");
    this.emit("tracks");
    await this.refreshView("keepScroll");
  }

  // ---------- view ----------

  async setView(view: View) {
    this.view = view;
    this.filters = { genre: null, artist: null, album: null };
    this.sort = null;
    this.selection.clear();
    this.emit("view");
    await this.refreshView();
  }

  private viewGen = 0;

  /** Reload the ids behind the current view (e.g. after a playlist changed). */
  async refreshView(mode: Keep = "reset") {
    const gen = ++this.viewGen;
    const v = this.view;
    if (v.kind === "library") {
      // Inbox tracks join the library once they're added.
      this.viewIds = this.sortCache().libraryIds.filter((id) => {
        const t = this.tracks.get(id)!;
        return !t.inbox && this.shown(t);
      });
    } else if (v.kind === "inbox") {
      // Newest first.
      const pos = this.sortCache().pos;
      this.viewIds = [...this.tracks.values()]
        .filter((t) => t.inbox && this.shown(t))
        .sort((a, b) => b.dateAdded - a.dateAdded || pos.get(a.id)! - pos.get(b.id)!)
        .map((t) => t.id);
    } else if (v.kind === "queue") {
      this.viewIds = this.queue.trackIds;
    } else {
      const ids = await api.playlistTrackIds(v.id);
      if (gen !== this.viewGen) return;
      this.viewIds = ids;
    }
    this.viewVersion++;
    this.recompute(mode);
  }

  get currentPlaylist(): Playlist | undefined {
    const v = this.view;
    return v.kind === "playlist" ? this.playlists.find((p) => p.id === v.id) : undefined;
  }

  /** Rows of the view before the browser filters are applied. */
  baseRows(): { t: Track; src: number }[] {
    const out: { t: Track; src: number }[] = [];
    this.viewIds.forEach((id, src) => {
      const t = this.tracks.get(id);
      if (t) out.push({ t, src });
    });
    return out;
  }

  /**
   * Rebuild the visible rows. "reset" clears the selection and scrolls to the top,
   * "keepScroll" clears only the selection, "keepAll" keeps both.
   */
  recompute(mode: Keep = "reset") {
    let rows = this.baseRows();
    const f = this.filters;
    if (f.genre) {
      const s = new Set(f.genre);
      rows = rows.filter((r) => s.has(r.t.genre));
    }
    if (f.artist) {
      const s = new Set(f.artist);
      rows = rows.filter((r) => s.has(artistOf(r.t)));
    }
    if (f.album) {
      const s = new Set(f.album);
      rows = rows.filter((r) => s.has(r.t.album));
    }

    const q = this.search.trim().toLowerCase();
    if (q) {
      const words = q.split(/\s+/);
      const hay = this.sortCache().searchText;
      rows = rows.filter((r) => {
        const text = hay.get(r.t.id) ?? "";
        return words.every((w) => text.includes(w));
      });
    }

    if (this.sort) {
      const { key, desc } = this.sort;
      const cache = this.sortCache();
      const value = cache.valueOf(key);
      const d = desc ? -1 : 1;
      // Sort on plain numbers computed once per row, ties in library order.
      const keyed = rows.map((r) => ({ r, v: value(r.t), p: cache.pos.get(r.t.id) ?? 0 }));
      keyed.sort((a, b) => (a.v === b.v ? a.p - b.p : a.v < b.v ? -d : d));
      rows = keyed.map((k) => k.r);
    }

    this.visible = rows.map((r) => r.t);
    this.visibleSource = rows.map((r) => r.src);
    this.listReset = mode === "reset";
    if (mode !== "keepAll") {
      this.selection.clear();
      this.anchor = -1;
    }
    this.emit("visible");
    this.emit("selection");
  }

  /** Show the library narrowed to an artist, album or genre (from the sidebar). */
  async showFiltered(filters: GroupFilter) {
    const one = (v: string | undefined) => (v === undefined ? null : [v]);
    const next: Filters = { genre: one(filters.genre), artist: one(filters.artist), album: one(filters.album) };
    if (this.view.kind !== "library") {
      this.view = { kind: "library" };
      this.filters = next;
      this.sort = null;
      this.selection.clear();
      this.emit("view");
      this.emit("jump");
      await this.refreshView();
    } else {
      this.filters = next;
      this.emit("jump");
      this.recompute();
    }
  }

  setFilter(key: keyof Filters, values: string[] | null) {
    this.filters[key] = values?.length ? values : null;
    // Narrowing an outer pane resets the panes to its right.
    if (key === "genre") this.filters.artist = this.filters.album = null;
    if (key === "artist") this.filters.album = null;
    this.emit("filter");
    this.recompute();
  }

  setSort(key: SortKey) {
    if (this.sort?.key === key) {
      this.sort = this.sort.desc ? null : { key, desc: true };
    } else {
      this.sort = { key, desc: false };
    }
    this.recompute();
  }

  selectedTracks(): Track[] {
    return [...this.selection].sort((a, b) => a - b).map((i) => this.visible[i]).filter(Boolean);
  }

  selectedIds(): number[] {
    return this.selectedTracks().map((t) => t.id);
  }

  // ---------- player ----------

  setRemoteQueue(q: RemoteQueue | null) {
    if (this.remoteQueue === q) return;
    this.remoteQueue = q;
    this.emit("remoteQueue");
  }

  queueNote(id: number): QueueNote | undefined {
    return this.queueNotes.get(id);
  }

  setQueueNotes(notes: Map<number, string>, source?: string) {
    if (this.queueNotes.set(notes, source)) this.emit("queue");
  }

  clearQueueNotes(ids?: readonly number[]) {
    if (this.queueNotes.clear(ids)) this.emit("queue");
  }

  setQueue(q: Omit<QueueState, "trackIds"> & { trackIds?: number[] }) {
    const listChanged = q.trackIds !== undefined;
    this.queue = { ...q, trackIds: q.trackIds ?? this.queue.trackIds };
    if (listChanged) this.queueNotes.reconcile(this.queue.trackIds);
    if (this.remoteQueue && (this.queue.trackIds.length > 0 || this.queue.current !== null)) {
      this.remoteQueue = null;
      this.emit("remoteQueue");
    }
    this.emit("queue");
    if (listChanged && this.view.kind === "queue") {
      this.viewIds = this.queue.trackIds;
      this.viewVersion++;
      this.recompute("keepAll");
    }
  }

  get nowPlaying(): Track | undefined {
    return this.tick.trackId !== null ? this.tracks.get(this.tick.trackId) : undefined;
  }

  /** Sort ranks and search text for the current tracks, rebuilt when they change. */
  sortCache(): SortCache {
    if (this.cache?.version !== this.tracksVersion) this.cache = new SortCache(this.tracks, this.tracksVersion);
    return this.cache;
  }

  /** Play the visible list starting at row `index`. */
  async playVisible(index: number) {
    if (this.view.kind === "queue") {
      await api.cmd("jump", this.visibleSource[index]);
    } else {
      await api.load(
        this.visible.map((t) => t.id),
        index,
      );
    }
  }
}

/** Rank of each distinct text value in collation order; equal-looking values share a rank. */
function ranks(values: Iterable<string>): Map<string, number> {
  const distinct = [...new Set(values)].filter((v) => v !== "").sort(collator.compare);
  const out = new Map<string, number>();
  let rank = 0;
  distinct.forEach((v, i) => {
    if (i > 0 && collator.compare(distinct[i - 1], v) !== 0) rank++;
    out.set(v, rank);
  });
  return out;
}

/**
 * Precomputed sort keys, so sorting compares numbers instead of text. Empty
 * and missing values sort last (Infinity).
 */
export class SortCache {
  /** Library order: album artist → album → disc → track number → title. */
  libraryIds: number[];
  /** Each track's position in library order (the tie-breaker for every sort). */
  pos = new Map<number, number>();
  /** Lowercased text that search matches against. */
  searchText = new Map<number, string>();
  private textRanks = new Map<string, Map<string, number>>();

  constructor(
    private tracks: Map<number, Track>,
    readonly version: number,
  ) {
    const all = [...tracks.values()];
    const artist = this.rankOf((t) => artistOf(t), "artistOf");
    const album = this.rankOf((t) => t.album, "album");
    const title = this.rankOf((t) => t.title, "title");
    const keyed = all.map((t) => [artist(t), album(t), t.discNo ?? 0, t.trackNo ?? 0, title(t), t.id] as const);
    keyed.sort((a, b) => a[0] - b[0] || a[1] - b[1] || a[2] - b[2] || a[3] - b[3] || a[4] - b[4]);
    this.libraryIds = keyed.map((k) => k[5]);
    this.libraryIds.forEach((id, i) => this.pos.set(id, i));
    for (const t of all) {
      this.searchText.set(t.id, `${t.title} ${t.artist} ${t.albumArtist} ${t.album} ${t.genre}`.toLowerCase());
    }
  }

  /** A function giving a track's rank for a text field, computed once per field. */
  private rankOf(get: (t: Track) => string, name: string): (t: Track) => number {
    let r = this.textRanks.get(name);
    if (!r) {
      r = ranks([...this.tracks.values()].map(get));
      this.textRanks.set(name, r);
    }
    const map = r;
    return (t) => map.get(get(t)) ?? Infinity;
  }

  /** A numeric sort value for any column. */
  valueOf(key: SortKey): (t: Track) => number {
    const sample = [...this.tracks.values()].find((t) => t[key] !== null && t[key] !== undefined)?.[key];
    if (typeof sample === "string") return this.rankOf((t) => t[key] as string, key);
    return (t) => {
      const v = t[key];
      return v === null || v === undefined ? Infinity : Number(v);
    };
  }
}

export const store = new Store();

setQueueActionHook((kind, trackIds) => {
  if (kind === "load") store.clearQueueNotes();
  else store.clearQueueNotes(trackIds);
});
