type Listener = () => void;

let prefix = "";
let history = [""];
let historyIndex = 0;
let jumping = false;
const folderListeners = new Set<Listener>();
const libraryListeners = new Set<Listener>();

export function currentFolder(): string {
  return prefix;
}

export function canGoBack(): boolean {
  return historyIndex > 0;
}

export function canGoForward(): boolean {
  return historyIndex < history.length - 1;
}

export function openFolder(next: string) {
  if (!jumping && next !== prefix) {
    history = history.slice(0, historyIndex + 1);
    history.push(next);
    historyIndex = history.length - 1;
  }
  prefix = next;
  for (const listener of folderListeners) listener();
}

export function goBack(): boolean {
  if (!canGoBack()) return false;
  jumping = true;
  historyIndex -= 1;
  prefix = history[historyIndex];
  for (const listener of folderListeners) listener();
  jumping = false;
  return true;
}

export function goForward(): boolean {
  if (!canGoForward()) return false;
  jumping = true;
  historyIndex += 1;
  prefix = history[historyIndex];
  for (const listener of folderListeners) listener();
  jumping = false;
  return true;
}

export function resetFolderHistory() {
  prefix = "";
  history = [""];
  historyIndex = 0;
  jumping = false;
}

export function watchFolder(listener: Listener): () => void {
  folderListeners.add(listener);
  return () => folderListeners.delete(listener);
}

/** Files or folders were created, renamed, moved, trashed, or restored. */
export function libraryChanged() {
  for (const listener of libraryListeners) listener();
}

export function watchLibrary(listener: Listener): () => void {
  libraryListeners.add(listener);
  return () => libraryListeners.delete(listener);
}
