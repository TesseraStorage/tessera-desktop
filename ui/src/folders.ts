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
