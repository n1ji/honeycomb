export interface ColTrack {
  key: string;
  /** Fixed width; columns without one stretch (`grow`) and shrink down to `min` pixels. */
  width?: string;
  min?: number;
  grow?: number;
}

function savedWidth(saved: number | undefined): number | undefined {
  return typeof saved === "number" && Number.isFinite(saved) && saved > 0 ? saved : undefined;
}

/** A column's grid track. A resized stretchy column keeps its width but still shrinks in narrow windows. */
export function columnTrack(c: ColTrack, saved: number | undefined): string {
  const w = savedWidth(saved);
  if (c.width) return w ? `${w}px` : c.width;
  return `minmax(${c.min ?? 0}px, ${w ? `${w}px` : `${c.grow ?? 1}fr`})`;
}

/** Minimum width of one column, matching the lower bound of `columnTrack`. */
export function columnMinWidth(c: ColTrack, saved: number | undefined): number {
  const w = savedWidth(saved);
  if (c.width) return w ?? (parseFloat(c.width) || 0);
  return c.min ?? 0;
}

/** Sum of the shown columns' minimum widths, in pixels. */
export function columnsMinWidth(cols: readonly ColTrack[], widths: Record<string, number> = {}): number {
  let sum = 0;
  for (const c of cols) sum += columnMinWidth(c, widths[c.key]);
  return sum;
}
