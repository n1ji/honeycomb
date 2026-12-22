export const MAX_NOTE_LENGTH = 60;

export interface QueueNote {
  text: string;
  source?: string;
}

const CONTROL_CHARS = /[\u0000-\u001f\u007f-\u009f\u2028\u2029]/g;

/** Clean a single note string from untrusted input, or null when empty/invalid. */
export function cleanNoteText(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  let text = raw.replace(CONTROL_CHARS, "").trim();
  if (!text) return null;
  if (text.length > MAX_NOTE_LENGTH) {
    text = text.slice(0, MAX_NOTE_LENGTH);
    const last = text.charCodeAt(text.length - 1);
    if (last >= 0xd800 && last <= 0xdbff) text = text.slice(0, -1);
    text = text.trim();
  }
  return text || null;
}

/** Validate and clean a plugin's track-id -> note map against the ids it is queueing or playing. */
export function cleanQueueNotes(raw: unknown, allowedIds: readonly number[]): Map<number, string> {
  const out = new Map<number, string>();
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) return out;
  const proto = Object.getPrototypeOf(raw);
  if (proto !== Object.prototype && proto !== null) return out;
  const allowed = new Set(allowedIds);
  if (!allowed.size) return out;
  for (const [key, val] of Object.entries(raw)) {
    const id = Number(key);
    if (!Number.isFinite(id) || String(id) !== key || !allowed.has(id)) continue;
    const text = cleanNoteText(val);
    if (text) out.set(id, text);
  }
  return out;
}

export function queueNoteTooltip(note: QueueNote): string {
  const who = note.source ? `${note.source} picked this` : "this song was picked";
  return `Why ${who}, compared with the songs before it at the time`;
}

interface Entry extends QueueNote {
  /** Survives one in-flight queue update (e.g. remove before enqueue) before first landing in trackIds. */
  grace: number;
}

/** In-memory notes keyed by track id for songs currently in the queue. */
export class QueueNoteStore {
  private entries = new Map<number, Entry>();

  get(id: number): QueueNote | undefined {
    const e = this.entries.get(id);
    return e ? { text: e.text, source: e.source } : undefined;
  }

  get size(): number {
    return this.entries.size;
  }

  set(notes: Map<number, string>, source?: string): boolean {
    if (!notes.size) return false;
    const cleanSource = cleanNoteText(source) ?? undefined;
    for (const [id, text] of notes) {
      this.entries.set(id, { text, source: cleanSource, grace: 1 });
    }
    return true;
  }

  clear(ids?: readonly number[]): boolean {
    if (!this.entries.size) return false;
    if (!ids) {
      this.entries.clear();
      return true;
    }
    let changed = false;
    for (const id of ids) {
      if (this.entries.delete(id)) changed = true;
    }
    return changed;
  }

  reconcile(trackIds: readonly number[]): void {
    if (!this.entries.size) return;
    const present = new Set(trackIds);
    for (const [id, e] of this.entries) {
      if (present.has(id)) e.grace = 0;
      else if (e.grace > 0) e.grace--;
      else this.entries.delete(id);
    }
  }
}
