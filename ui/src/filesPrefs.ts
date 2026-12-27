export type FilesView = "grid" | "list";
export type FilesSort = "name" | "size" | "updated";

const VIEW_KEY = "tessera-files-view";
const SORT_KEY = "tessera-files-sort";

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

export function readFilesView(): FilesView {
  return read(VIEW_KEY) === "list" ? "list" : "grid";
}

export function readFilesSort(): FilesSort {
  const value = read(SORT_KEY);
  return value === "size" || value === "updated" ? value : "name";
}

export function saveFilesView(view: FilesView) {
  write(VIEW_KEY, view);
}

export function saveFilesSort(sort: string) {
  if (sort === "name" || sort === "size" || sort === "updated") write(SORT_KEY, sort);
}

export function resetFilesPrefs() {
  try {
    localStorage.removeItem(VIEW_KEY);
    localStorage.removeItem(SORT_KEY);
  } catch {
    /* ignore */
  }
}
