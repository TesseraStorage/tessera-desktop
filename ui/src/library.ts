type Listener = () => void;

let prefix = "";
const folderListeners = new Set<Listener>();
const libraryListeners = new Set<Listener>();

export function currentFolder(): string {
  return prefix;
}

export function openFolder(next: string) {
  if (prefix === next) return;
  prefix = next;
  for (const listener of folderListeners) listener();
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
