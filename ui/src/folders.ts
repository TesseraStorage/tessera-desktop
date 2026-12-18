import { browse } from "./api";
import type { Entry } from "./types";

/** Folders from one listing, skipping anything that is being moved. */
export function listedFolders(
  rows: Pick<Entry, "entry_kind" | "path">[],
  moving: string[],
  seen: ReadonlySet<string>,
): string[] {
  const next: string[] = [];
  for (const row of rows) {
    if (row.entry_kind !== "folder" || !row.path || seen.has(row.path)) continue;
    if (moving.some((path) => path && (row.path === path || row.path.startsWith(`${path}/`)))) continue;
    next.push(row.path);
  }
  return next;
}

/** Every folder the file list can already see, a few levels deep. */
export async function listFolders(moving: string[]): Promise<string[]> {
  const found: string[] = [];
  const seen = new Set<string>();
  let level = [""];
  for (let depth = 0; depth < 8 && level.length > 0 && found.length < 200; depth += 1) {
    const next: string[] = [];
    for (const prefix of level) {
      let rows: Pick<Entry, "entry_kind" | "path">[] = [];
      try {
        rows = await browse(prefix, "", "name");
      } catch {
        continue;
      }
      for (const path of listedFolders(rows, moving, seen)) {
        seen.add(path);
        found.push(path);
        next.push(path);
        if (found.length >= 200) break;
      }
      if (found.length >= 200) break;
    }
    level = next;
  }
  found.sort((a, b) => a.localeCompare(b));
  return found;
}

export interface FolderNode {
  name: string;
  path: string;
  children: FolderNode[];
}

/** Nested folders from a flat path list. A missing parent is filled in. */
export function buildFolderTree(paths: string[]): FolderNode[] {
  const known = new Set<string>();
  for (const path of paths) {
    const parts = path.split("/").filter(Boolean);
    let acc = "";
    for (const part of parts) {
      acc = acc ? `${acc}/${part}` : part;
      known.add(acc);
    }
  }
  const nodes = new Map<string, FolderNode>();
  const roots: FolderNode[] = [];
  const ordered = [...known].sort(
    (a, b) => a.split("/").length - b.split("/").length || a.localeCompare(b),
  );
  for (const path of ordered) {
    const slash = path.lastIndexOf("/");
    const node: FolderNode = { name: slash === -1 ? path : path.slice(slash + 1), path, children: [] };
    nodes.set(path, node);
    if (slash === -1) roots.push(node);
    else nodes.get(path.slice(0, slash))?.children.push(node);
  }
  const sortNodes = (list: FolderNode[]) => {
    list.sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: "base", numeric: true }));
    for (const node of list) sortNodes(node.children);
  };
  sortNodes(roots);
  return roots;
}

/** Parents that have to be open for this folder to be visible. */
export function ancestorFolders(path: string): string[] {
  const parts = path.split("/").filter(Boolean);
  const out: string[] = [];
  let acc = "";
  for (let index = 0; index < parts.length - 1; index += 1) {
    acc = acc ? `${acc}/${parts[index]}` : parts[index];
    out.push(acc);
  }
  return out;
}

/** Folders stay above files. Order inside each group is kept. */
export function foldersAboveFiles<T extends { entry_kind: string }>(rows: T[]): T[] {
  const folders: T[] = [];
  const files: T[] = [];
  for (const row of rows) {
    if (row.entry_kind === "folder") folders.push(row);
    else files.push(row);
  }
  if (folders.length === 0 || files.length === 0) return rows;
  return [...folders, ...files];
}

function baseName(path: string): string {
  const slash = path.lastIndexOf("/");
  return slash === -1 ? path : path.slice(slash + 1);
}

/** Where the open folder goes after one of the moved folders changes place. */
export function prefixAfterMove(prefix: string, moved: string[], dest: string): string {
  const folder = dest.replace(/\/+$/, "");
  for (const from of moved) {
    if (prefix === from || prefix.startsWith(`${from}/`)) {
      const target = folder ? `${folder}/${baseName(from)}` : baseName(from);
      return `${target}${prefix.slice(from.length)}`;
    }
  }
  return prefix;
}

/** The nearest folder that is still there after a delete. */
export function prefixAfterRemoval(prefix: string, removed: string[]): string {
  for (const from of removed) {
    if (prefix === from || prefix.startsWith(`${from}/`)) {
      const slash = from.lastIndexOf("/");
      return slash === -1 ? "" : from.slice(0, slash);
    }
  }
  return prefix;
}
