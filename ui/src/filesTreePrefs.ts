const OPEN_KEY = "tessera-files-tree-open";
const EXPANDED_KEY = "tessera-files-tree-expanded";

function read(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

function write(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    /* private mode still keeps the in-memory choice for this visit */
  }
}

/** Saved Files-tree open choice. Null means the user has not chosen yet. */
export function readFilesTreeOpen(): boolean | null {
  const value = read(OPEN_KEY);
  if (value === "1") return true;
  if (value === "0") return false;
  return null;
}

export function saveFilesTreeOpen(open: boolean) {
  write(OPEN_KEY, open ? "1" : "0");
}

export function readFilesTreeExpanded(): string[] {
  try {
    const raw = read(EXPANDED_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw) as unknown;
    return Array.isArray(parsed) ? parsed.filter((item): item is string => typeof item === "string") : [];
  } catch {
    return [];
  }
}

export function saveFilesTreeExpanded(paths: Iterable<string>) {
  write(EXPANDED_KEY, JSON.stringify([...paths]));
}

export function resetFilesTreePrefs() {
  try {
    localStorage.removeItem(OPEN_KEY);
    localStorage.removeItem(EXPANDED_KEY);
  } catch {
    /* ignore */
  }
}
