export const FOCUS_REFETCH_MS = 5 * 60 * 1000;

export function formatOfferTime(secs: number): string {
  if (!Number.isFinite(secs) || secs < 0) secs = 0;
  const s = Math.floor(secs % 60);
  const m = Math.floor(secs / 60) % 60;
  const hrs = Math.floor(secs / 3600);
  const ss = String(s).padStart(2, "0");
  return hrs ? `${hrs}:${String(m).padStart(2, "0")}:${ss}` : `${m}:${ss}`;
}

export function queueRemaining(total: number, current: number): number {
  if (total <= 0 || current < 0 || current >= total) return 0;
  return total - 1 - current;
}

export function formatQueueOfferMeta(remaining: number, position: number): string {
  const parts: string[] = [];
  if (remaining > 0) {
    parts.push(`${remaining.toLocaleString()} more song${remaining === 1 ? "" : "s"}`);
  }
  if (Number.isFinite(position) && Math.floor(position) > 0) {
    parts.push(`${formatOfferTime(position)} in`);
  }
  return parts.join(" · ");
}

export function shouldRefetchOnFocus(blurredAt: number | null, now: number, minAwayMs = FOCUS_REFETCH_MS): boolean {
  return blurredAt !== null && now - blurredAt >= minAwayMs;
}

export function canOfferRemoteQueue(opts: {
  queueSync: string | undefined;
  serverCount: number;
  queueLen: number;
  playingTrackId: number | null;
}): boolean {
  return opts.queueSync !== "off" && opts.serverCount > 0 && opts.queueLen === 0 && opts.playingTrackId === null;
}
