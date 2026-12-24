/** Whether a text has every word of a lowercased query. A word typed three times has to be in there three times ("my my my"). */
export function matcher(query: string): (text: string) => boolean {
  const need = new Map<string, number>();
  for (const w of query.split(/\s+/)) if (w) need.set(w, (need.get(w) ?? 0) + 1);
  const words = [...need];
  return (text) =>
    words.every(([w, times]) => {
      let at = -w.length;
      for (let i = 0; i < times; i++) {
        at = text.indexOf(w, at + w.length);
        if (at < 0) return false;
      }
      return true;
    });
}

/** Best matches first: the exact name, names starting with the query, names containing it, then the rest in their old order. */
export function bestFirst<T>(items: T[], query: string, nameOf: (item: T) => string): T[] {
  const ranks: T[][] = [[], [], [], []];
  for (const item of items) {
    const name = nameOf(item).trim().toLowerCase();
    ranks[name === query ? 0 : name.startsWith(query) ? 1 : name.includes(query) ? 2 : 3].push(item);
  }
  return ranks.flat();
}
