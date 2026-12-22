/** Where an outside file drop should be stored. */

export type DropPlatform = "macos" | "windows" | "linux";

export interface DropPoint {
  x: number;
  y: number;
}

/**
 * Tauri labels every drag position as physical pixels. wry 0.58 does not:
 * macOS `draggingLocation()` returns AppKit points and GTK reports widget
 * coordinates, both of which already match CSS pixels on the page. Only
 * Windows `ScreenToClient` reports physical pixels on a DPI-aware window.
 */
export function dropClientPoint(
  position: DropPoint,
  devicePixelRatio: number,
  platform: DropPlatform,
): DropPoint {
  const scale = platform === "windows" ? devicePixelRatio || 1 : 1;
  return { x: position.x / scale, y: position.y / scale };
}

export function dropPlatform(userAgent: string): DropPlatform {
  if (/Windows/i.test(userAgent)) return "windows";
  if (/Mac/i.test(userAgent)) return "macos";
  return "linux";
}

export interface DropFolderNode {
  closest(selector: string): DropFolderNode | null;
  getAttribute(name: string): string | null;
}

/** `null` when the pointer is not on a folder. `""` is the top level. */
export function readDropFolder(element: DropFolderNode | null): string | null {
  const node = element?.closest("[data-drop-folder]");
  if (!node) return null;
  return node.getAttribute("data-drop-folder") ?? "";
}

export function uploadFolderForDrop(hoveredFolder: string | null, currentFolder: string): string {
  return hoveredFolder ?? currentFolder;
}

export interface RecentDrop {
  key: string;
  at: number;
}

/** A drop from this computer is ignored while an in-app drag is underway or just ended. */
export function externalDropAllowed(internalBlocked: boolean): boolean {
  return !internalBlocked;
}

/** Ignore the same paths if the page drop and the window drop both arrive. */
export function acceptFileDrop(
  paths: string[],
  now: number,
  recent: RecentDrop | null,
  windowMs = 750,
): { accept: boolean; recent: RecentDrop | null } {
  if (paths.length === 0) return { accept: false, recent };
  const key = [...paths].sort().join("\n");
  if (recent && recent.key === key && now - recent.at < windowMs) {
    return { accept: false, recent };
  }
  return { accept: true, recent: { key, at: now } };
}
