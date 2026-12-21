import type { Track } from "./api";

export function artistOf(t: Pick<Track, "artist" | "albumArtist">): string {
  return t.albumArtist || t.artist;
}

/**
 * One collator for every text comparison: case- and accent-insensitive.
 * (`localeCompare` with options builds a new one on every call, which made
 * sorting 100k tracks take seconds.)
 */
export const collator = new Intl.Collator(undefined, { sensitivity: "base" });
