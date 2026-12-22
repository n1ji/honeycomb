export interface SubmenuAnchor {
  left: number;
  right: number;
  top: number;
}

export interface SubmenuSize {
  width: number;
  height: number;
}

export interface SubmenuPosition {
  /** Left offset relative to `row.left`, in pixels. */
  left: number;
  /** Top offset relative to `row.top`, in pixels. */
  top: number;
  /** True when the submenu opens to the left of the parent row. */
  flipped: boolean;
  /** True when neither side fits and `left` had to be clamped to the viewport. */
  clampedX: boolean;
}

export const SUBMENU_MARGIN = 4;
export const SUBMENU_OFFSET_Y = -5;

/**
 * Position a submenu relative to its parent row so it stays inside the
 * viewport with `margin` px of room, flipping left when it won't fit on the
 * right and moving up only as far as needed (never above the top margin).
 */
export function positionSubmenu(
  row: SubmenuAnchor,
  sub: SubmenuSize,
  viewport: SubmenuSize,
  margin = SUBMENU_MARGIN,
  offsetY = SUBMENU_OFFSET_Y,
): SubmenuPosition {
  const fitsRight = row.right + sub.width <= viewport.width - margin;
  const fitsLeft = row.left - sub.width >= margin;
  const flipped = !fitsRight && (fitsLeft || row.left - margin > viewport.width - margin - row.right);
  const clampedX = !fitsRight && !fitsLeft;
  const rawX = flipped ? row.left - sub.width : row.right;
  const maxX = Math.max(margin, viewport.width - margin - sub.width);
  const x = clampedX ? Math.max(margin, Math.min(rawX, maxX)) : rawX;
  const maxY = viewport.height - margin - sub.height;
  const y = Math.max(margin, Math.min(row.top + offsetY, maxY));
  return { left: x - row.left, top: y - row.top, flipped, clampedX };
}
