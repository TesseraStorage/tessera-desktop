export const GRID_MIN_TILE = 196;
export const GRID_GAP = 12;
export const LIST_GAP = 0;
export const VIRTUAL_OVERSCAN = 3;

export function columnCount(width: number, minTile = GRID_MIN_TILE, gap = GRID_GAP): number {
  if (width <= 0) return 1;
  return Math.max(1, Math.floor((width + gap) / (minTile + gap)));
}

export interface VirtualRange {
  start: number;
  end: number;
  totalHeight: number;
  startRow: number;
}

export function virtualRange({
  count,
  columns,
  rowHeight,
  gap,
  scrollTop,
  viewportHeight,
  overscan,
}: {
  count: number;
  columns: number;
  rowHeight: number;
  gap: number;
  scrollTop: number;
  viewportHeight: number;
  overscan: number;
}): VirtualRange {
  const cols = Math.max(1, columns);
  const rows = Math.ceil(count / cols) || 0;
  const stride = Math.max(1, rowHeight + gap);
  const totalHeight = rows === 0 ? 0 : rows * rowHeight + Math.max(0, rows - 1) * gap;
  if (count === 0) return { start: 0, end: 0, totalHeight: 0, startRow: 0 };
  if (viewportHeight <= 0 || rowHeight <= 0) {
    return { start: 0, end: count, totalHeight, startRow: 0 };
  }
  const maxScroll = Math.max(0, totalHeight - viewportHeight);
  const top = Math.min(Math.max(0, scrollTop), maxScroll);
  const startRow = Math.max(0, Math.floor(top / stride) - overscan);
  const visible = Math.ceil(viewportHeight / stride) + 1;
  const endRow = Math.min(rows, startRow + visible + overscan * 2);
  return {
    start: startRow * cols,
    end: Math.min(count, endRow * cols),
    totalHeight,
    startRow,
  };
}

export function nextFocusIndex({
  index,
  count,
  columns,
  key,
  view,
}: {
  index: number;
  count: number;
  columns: number;
  key: string;
  view: "grid" | "list";
}): number {
  if (count <= 0) return 0;
  const current = Math.min(Math.max(0, index), count - 1);
  const cols = view === "grid" ? Math.max(1, columns) : 1;
  if (key === "Home") return 0;
  if (key === "End") return count - 1;
  if (key === "ArrowRight" && view === "grid") return Math.min(count - 1, current + 1);
  if (key === "ArrowLeft" && view === "grid") return Math.max(0, current - 1);
  if (key === "ArrowDown") return Math.min(count - 1, current + cols);
  if (key === "ArrowUp") return Math.max(0, current - cols);
  return current;
}

export function rowOffset(row: number, rowHeight: number, gap: number): number {
  return row * (rowHeight + gap);
}
