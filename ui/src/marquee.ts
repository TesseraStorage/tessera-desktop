export type Rect = { left: number; top: number; right: number; bottom: number };

export function normalizeRect(a: { x: number; y: number }, b: { x: number; y: number }): Rect {
  return {
    left: Math.min(a.x, b.x),
    top: Math.min(a.y, b.y),
    right: Math.max(a.x, b.x),
    bottom: Math.max(a.y, b.y),
  };
}

export function rectsIntersect(a: Rect, b: Rect): boolean {
  return a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top;
}

export function itemBox({
  index,
  columns,
  rowHeight,
  gap,
  view,
  gridWidth,
}: {
  index: number;
  columns: number;
  rowHeight: number;
  gap: number;
  view: "grid" | "list";
  gridWidth: number;
}): Rect {
  if (view === "list") {
    const top = index * (rowHeight + gap);
    return { left: 0, top, right: gridWidth, bottom: top + rowHeight };
  }
  const cols = Math.max(1, columns);
  const col = index % cols;
  const row = Math.floor(index / cols);
  const tileWidth = cols === 1 ? gridWidth : (gridWidth - gap * (cols - 1)) / cols;
  const left = col * (tileWidth + gap);
  const top = row * (rowHeight + gap);
  return { left, top, right: left + tileWidth, bottom: top + rowHeight };
}

export function pathsInMarquee({
  paths,
  box,
  columns,
  rowHeight,
  gap,
  view,
  gridWidth,
}: {
  paths: string[];
  box: Rect;
  columns: number;
  rowHeight: number;
  gap: number;
  view: "grid" | "list";
  gridWidth: number;
}): string[] {
  return paths.filter((_, index) =>
    rectsIntersect(
      box,
      itemBox({ index, columns, rowHeight, gap, view, gridWidth }),
    ),
  );
}
