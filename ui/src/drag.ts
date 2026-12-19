export const INTERNAL_DRAG = "application/x-tessera-paths";
export const MOVE_EVENT = "tessera-move";

let dragging = false;
let current: string[] = [];
let endedAt = 0;

export function beginInternalDrag(paths: string[]) {
  dragging = true;
  endedAt = 0;
  current = paths.filter(Boolean);
}

export function endInternalDrag() {
  dragging = false;
  current = [];
  endedAt = Date.now();
}

/** An in-app drag must not be treated as a file dropped from this computer. */
export function internalDragBlocksUpload(now = Date.now(), windowMs = 1000): boolean {
  return dragging || (endedAt > 0 && now - endedAt < windowMs);
}

export function internalDragActive(): boolean {
  return dragging;
}

export function draggedPaths(): string[] {
  return current;
}

export function readDragPaths(data: string): string[] {
  if (!data) return [];
  try {
    const parsed = JSON.parse(data) as unknown;
    if (!Array.isArray(parsed)) return [];
    return parsed.filter((item): item is string => typeof item === "string" && item.length > 0);
  } catch {
    return [];
  }
}

/** Items that would actually change folders. A folder cannot move into itself. */
export function pathsToMove(paths: string[], dest: string): string[] {
  const folder = dest.replace(/\/+$/, "");
  return paths.filter((path) => {
    const item = path.replace(/\/+$/, "");
    if (!item || item === folder) return false;
    if (folder.startsWith(`${item}/`)) return false;
    const slash = item.lastIndexOf("/");
    const parent = slash === -1 ? "" : item.slice(0, slash);
    return parent !== folder;
  });
}

export function requestMove(paths: string[], dest: string) {
  const moving = pathsToMove(paths, dest);
  if (moving.length === 0 || typeof window === "undefined") return;
  window.dispatchEvent(new CustomEvent(MOVE_EVENT, { detail: { paths: moving, dest } }));
}
