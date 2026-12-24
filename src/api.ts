import { convertFileSrc, invoke } from "@tauri-apps/api/core";

export interface Track {
  id: number;
  path: string;
  title: string;
  artist: string;
  albumArtist: string;
  album: string;
  genre: string;
  composer: string;
  comment: string;
  year: number | null;
  trackNo: number | null;
  discNo: number | null;
  duration: number;
  bitrate: number | null;
  sampleRate: number | null;
  format: string;
  /** Half-stars, 0-10. */
  rating: number;
  playCount: number;
  lastPlayed: number | null;
  dateAdded: number;
  mtime: number;
  hasArt: boolean;
  loved: boolean;
  /** Newly found and not reviewed yet. */
  inbox: boolean;
  /** Bits per sample, for lossless files. */
  bitDepth: number | null;
  /** Measured tempo; null until the Sound analysis plugin got to it, or with no steady beat. */
  bpm: number | null;
  /** 0-100, from the Sound analysis plugin. */
  grit: number | null;
  punch: number | null;
  density: number | null;
}

/** A Subsonic or OpenSubsonic server the library mirrors. */
export interface Server {
  id: number;
  name: string;
  url: string;
  username: string;
  server: string;
  version: string;
  lastSync: number | null;
  error: string | null;
  tracks: number;
  /** Songs kept on this computer. */
  pinned: number;
  /** Changes not sent to the server yet. */
  waiting: number;
  /** Songs it stopped listing, kept because there were so many. */
  missing: number;
}

/** `remote`: on the server only; `downloading`/`pinned`: an offline copy on its way or kept; `local-only`: kept, gone from the server. */
export type RemoteState = "remote" | "downloading" | "pinned" | "local-only";

export interface ServerSync {
  id: number;
  songs: number;
  done: boolean;
  error: string | null;
  /** A background sync, which stays out of sight. */
  quiet: boolean;
}

/** A file removed from the Inbox that scans skip. */
/** A file the scanner couldn't read, and why. */
export interface UnreadableFile {
  path: string;
  error: string;
}

export interface IgnoredFile {
  path: string;
  /** Unix seconds. */
  ignoredAt: number;
}

export interface SmartRule {
  field: string;
  op: string;
  value: string;
}

export interface SmartRules {
  match: "all" | "any";
  rules: SmartRule[];
  limit: number | null;
  sortBy: string | null;
  sortDesc: boolean;
}

export interface Playlist {
  id: number;
  name: string;
  kind: "manual" | "smart";
  rules: SmartRules | null;
  readonly: boolean;
}

export type Repeat = "off" | "all" | "one";

export interface QueueState {
  trackIds: number[];
  current: number | null;
  shuffle: boolean;
  repeat: Repeat;
  volume: number;
  error: string | null;
}

export interface RemoteQueue {
  sourceId: number;
  sourceName: string;
  trackIds: number[];
  current: number;
  /** Seconds into the current song. */
  position: number;
  changed: number | null;
  changedBy: string | null;
}

/** What's playing and how it reaches the speakers (`player-signal`). */
export interface Signal {
  trackId: number;
  source: { codec: string; lossless: boolean; bits: number | null; rate: number | null; channels: number | null } | null;
  /** ReplayGain applied, in dB; null when it's off or the song has no gain tags. */
  replayGain: number | null;
  /** ReplayGain is on, but this song has no gain tags. */
  replayGainMissing: boolean;
  /** Active equalizer preset (or "Custom") when on, else null. */
  equalizer: string | null;
  /** Null while the output is closed. */
  output: { device: string | null; rate: number; channels: number; format: string } | null;
}

export interface EqSettings {
  enabled: boolean;
  preamp: number;
  bands: number[];
}

export interface EqPreset {
  id: string;
  name: string;
  preamp: number;
  bands: number[];
}

export interface EqInfo {
  freqs: number[];
  minDb: number;
  maxDb: number;
  presets: EqPreset[];
}

export interface Tick {
  trackId: number | null;
  position: number;
  duration: number;
  playing: boolean;
}

/** Fields left undefined are not changed; "" clears a field. */
export interface TagEdit {
  title?: string;
  artist?: string;
  albumArtist?: string;
  album?: string;
  genre?: string;
  composer?: string;
  comment?: string;
  year?: string;
  trackNo?: string;
  discNo?: string;
  artPath?: string;
  removeArt?: boolean;
}

export interface ImportPreview {
  libraryTracks: number;
  stats: {
    tracks: number;
    matched: number;
    unmatched: number;
    withStats: number;
    rated: number;
    played: number;
    loved: number;
  } | null;
  playlists: {
    index: number;
    name: string;
    source: string;
    total: number;
    matched: number;
    placeholders: number;
    missing: number;
    exists: boolean;
  }[];
  report: string;
}

export interface ImportOutcome {
  statsUpdated: number;
  playlistsCreated: number;
  playlistsReplaced: number;
  placeholdersSkipped: number;
  missingSkipped: number;
}

export interface UpdateStatus {
  state: "upToDate" | "behind" | "ahead" | "diverged" | "unknown";
  behind: number;
  ahead: number;
  local: string;
  remote: string;
  repo: string;
  message: string;
  /** "checkout": compared with GitHub's main through git; "release": with the newest release. */
  source: "checkout" | "release";
  /** The newest release's page (release checks only). */
  url: string;
  /** The newest release's signed update manifest, when it can be installed from inside the app. */
  updateUrl: string;
}

export interface SyncConvert {
  format: "mp3" | "aac" | "vorbis" | "flac16";
  quality: "high" | "smaller";
}

/** An album, told apart from same-named ones by its artist (album artist, else track artist). */
export interface AlbumPick {
  artist: string;
  album: string;
}

export interface SyncProfile {
  /** Folder on the device that the music goes into. */
  dest: string;
  wholeLibrary: boolean;
  playlists: number[];
  /** Every track by these artists, now and later. Missing in profiles saved before they existed. */
  artists?: string[];
  albums?: AlbumPick[];
  /** Remove synced files that are no longer chosen. */
  removeUnselected: boolean;
  /** Convert lossless files to this; missing or null copies everything as it is. */
  convert?: SyncConvert | null;
  /** Sync again after each server sync. Missing until the destination has been looked at. */
  autoUpdate?: boolean;
  /** Minutes the Rockbox player's clock is ahead of UTC; missing or null uses this computer's time zone. */
  rockboxOffsetMin?: number | null;
  /** This computer's current UTC offset in minutes; filled in on each run, not saved. */
  localOffsetMin?: number;
}

export interface DevicePlay {
  trackId: number;
  playedAt: number;
}

export interface SyncTarget {
  exists: boolean;
  rockbox: boolean;
  freeBytes: number | null;
  syncedFiles: number;
  /** On this computer's own disk, not a removable drive. */
  local: boolean;
}

export interface SyncReport {
  copied: number;
  unchanged: number;
  removed: number;
  playlists: number;
  bytesCopied: number;
  playsImported: number;
  plays: DevicePlay[];
  failed: string[];
  cancelled: boolean;
}

export interface Lyrics {
  source: "embedded" | "file" | "server" | "lrclib" | "none";
  synced: boolean;
  instrumental: boolean;
  lines: { time: number | null; text: string }[];
}

export type StatsRange = "week" | "month" | "year" | "all";

export interface RankedArtist {
  artist: string;
  plays: number;
  seconds: number;
  artTrackId: number | null;
}

export interface RankedAlbum {
  album: string;
  artist: string;
  plays: number;
  seconds: number;
  artTrackId: number | null;
}

export interface RankedTrack {
  trackId: number;
  title: string;
  artist: string;
  album: string;
  plays: number;
  skips: number;
  seconds: number;
}

export interface ListeningStats {
  loggingEnabled: boolean;
  totalRecorded: number;
  range: StatsRange;
  totalSeconds: number;
  plays: number;
  skips: number;
  earlySkips: number;
  skipRate: number;
  uniqueTracks: number;
  topArtists: RankedArtist[];
  topAlbums: RankedAlbum[];
  topTracks: RankedTrack[];
  mostSkipped: RankedTrack[];
}

export const api = {
  /** The whole library. It arrives as field names plus one array per track (much smaller than objects). */
  getTracks: async () => {
    const table = await invoke<{ fields: string[]; rows: unknown[][] }>("get_tracks");
    const { fields, rows } = table;
    return rows.map((row) => {
      const t: Record<string, unknown> = {};
      for (let i = 0; i < fields.length; i++) t[fields[i]] = row[i];
      return t as unknown as Track;
    });
  },
  getFolders: () => invoke<string[]>("get_folders"),
  addFolder: (path: string) => invoke<void>("add_folder", { path }),
  removeFolder: (path: string) => invoke<void>("remove_folder", { path }),
  rescan: () => invoke<void>("rescan"),
  setRating: (ids: number[], rating: number) => invoke<void>("set_rating", { ids, rating }),
  setLoved: (ids: number[], loved: boolean) => invoke<void>("set_loved", { ids, loved }),
  /** Add Inbox tracks to the library; all of them when `ids` is null. */
  clearInbox: (ids: number[] | null = null) => invoke<void>("clear_inbox", { ids }),
  /** Remove Inbox tracks (files stay on disk) and skip them on later scans. Returns the removed ids. */
  ignoreInboxTracks: (ids: number[]) => invoke<number[]>("ignore_inbox_tracks", { ids }),
  ignoredFiles: () => invoke<IgnoredFile[]>("ignored_files"),
  /** Stop ignoring files; a rescan brings them back into the Inbox. */
  unignoreFiles: (paths: string[]) => invoke<void>("unignore_files", { paths }),
  unreadableFiles: () => invoke<UnreadableFile[]>("unreadable_files"),
  /** Forget which files failed and rescan, so every one is read again. */
  retryUnreadable: () => invoke<void>("retry_unreadable"),
  unwatchedFolders: () => invoke<[string, string][]>("unwatched_folders"),
  /** Songs in the listening history (what was played and how it ended). */
  listenCount: () => invoke<number>("listen_count"),
  clearListens: () => invoke<void>("clear_listens"),
  listeningStats: (range: StatsRange) => invoke<ListeningStats>("get_listening_stats", { range }),
  editTags: (ids: number[], edit: TagEdit) => invoke<Track[]>("edit_tags", { ids, edit }),

  getSettings: () => invoke<Record<string, string>>("get_settings"),
  setSetting: (key: string, value: string) => invoke<void>("set_setting", { key, value }),

  getPlaylists: () => invoke<Playlist[]>("get_playlists"),
  createPlaylist: (name: string, rules: SmartRules | null = null, trackIds: number[] | null = null) =>
    invoke<Playlist>("create_playlist", { name, rules, trackIds }),
  updatePlaylist: (id: number, name: string, rules: SmartRules | null = null) =>
    invoke<void>("update_playlist", { id, name, rules }),
  deletePlaylist: (id: number) => invoke<void>("delete_playlist", { id }),
  playlistTrackIds: (id: number) => invoke<number[]>("playlist_track_ids", { id }),
  previewSmart: (rules: SmartRules) => invoke<number>("preview_smart", { rules }),
  setPlaylistTracks: (id: number, trackIds: number[]) => invoke<void>("set_playlist_tracks", { id, trackIds }),
  addToPlaylist: (id: number, trackIds: number[]) => invoke<void>("add_to_playlist", { id, trackIds }),
  exportM3u: (id: number, name: string) => invoke<boolean>("export_m3u", { id, name }),
  importM3u: (path: string) => invoke<Playlist>("import_m3u", { path }),
  importPreview: (xmlPath: string | null, m3uPaths: string[]) =>
    invoke<ImportPreview>("import_preview", { xmlPath, m3uPaths }),
  importApply: (xmlPath: string | null, m3uPaths: string[], importStats: boolean, playlists: number[]) =>
    invoke<ImportOutcome>("import_apply", { xmlPath, m3uPaths, importStats, playlists }),
  saveText: (name: string, text: string) => invoke<boolean>("save_text", { name, text }),
  artworkExt: (trackId: number) => invoke<string | null>("artwork_ext", { trackId }),
  saveArtwork: (trackId: number, name: string) => invoke<boolean>("save_artwork", { trackId, name }),
  lyrics: (trackId: number) => invoke<Lyrics>("get_lyrics", { trackId }),
  syncTarget: (dest: string) => invoke<SyncTarget>("sync_target", { dest }),
  syncIsRockbox: (dest: string) => invoke<boolean>("sync_is_rockbox", { dest }),
  syncRun: (profile: SyncProfile) => invoke<SyncReport>("sync_run", { profile }),
  syncCancel: () => invoke<void>("sync_cancel"),
  /** Which conversion formats this system can make. */
  syncFormats: () => invoke<{ aac: boolean }>("sync_formats"),
  uiReady: (tracks: number, pluginErrors: string[]) => invoke<void>("ui_ready", { tracks, pluginErrors }),
  updateStatus: (refresh = false) => invoke<UpdateStatus>("update_status", { refresh }),
  /** Downloads, installs and restarts; resolves only if something went wrong before the restart. */
  updateInstall: () => invoke<void>("update_install"),

  servers: () => invoke<Server[]>("servers"),
  serverAdd: (url: string, username: string, password: string, certPath?: string, certPassword?: string) =>
    invoke<number>("server_add", { url, username, password, certPath: certPath || null, certPassword: certPassword || null }),
  serverSync: (id: number, agreed = 0) => invoke<boolean>("server_sync", { id, agreed }),
  serverRemove: (id: number, keep: boolean) => invoke<{ kept: number; deleted: number; folder: string | null }>("server_remove", { id, keep }),
  remoteStates: () => invoke<{ ids: number[]; states: RemoteState[] }>("remote_states"),
  /** Keep songs on this computer; with `albums`, their whole albums, including songs added later. */
  remotePin: (ids: number[], albums: boolean) => invoke<number>("remote_pin", { ids, albums }),
  remoteUnpin: (ids: number[]) => invoke<void>("remote_unpin", { ids }),
  remoteQueue: () => invoke<RemoteQueue | null>("remote_queue"),

  load: (trackIds: number[], index: number, position?: number) => {
    onQueueAction?.("load", trackIds);
    return invoke<void>("player_load", position === undefined ? { trackIds, index } : { trackIds, index, position });
  },
  enqueue: (trackIds: number[], next: boolean) => {
    onQueueAction?.("enqueue", trackIds);
    return invoke<void>("player_enqueue", { trackIds, next });
  },
  cmd: (cmd: string, value?: number) => invoke<void>("player_cmd", { cmd, value }),
  removeFromQueue: (indices: number[]) => invoke<void>("player_remove", { indices }),
  /** Move queue items so they sit together before index `to`. */
  moveInQueue: (indices: number[], to: number) => invoke<void>("player_move", { indices, to }),
  eqInfo: () => invoke<EqInfo>("eq_info"),
  setEq: (eq: EqSettings) => invoke<void>("player_eq", { eq }),
};

let onQueueAction: ((kind: "load" | "enqueue", trackIds: number[]) => void) | null = null;

export function setQueueActionHook(fn: ((kind: "load" | "enqueue", trackIds: number[]) => void) | null) {
  onQueueAction = fn;
}

const artVersions = new Map<number, number>();

export function artUrl(id: number): string {
  const v = artVersions.get(id) ?? 0;
  return convertFileSrc(String(id), "art") + (v ? `?v=${v}` : "");
}

/** Force reloading a track's artwork after it changed. */
export function bumpArt(id: number) {
  artVersions.set(id, (artVersions.get(id) ?? 0) + 1);
}
