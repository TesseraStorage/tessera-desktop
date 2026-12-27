export function renameNameError(current: string, next: string): string | null {
  const name = next.trim();
  if (!name) return "Enter a name.";
  if (name === current) return "That is already the name.";
  if (name === "." || name === "..") return "That name can't be used.";
  if (name.includes("/") || name.includes("\\")) return "Names can't contain / or \\.";
  return null;
}

/** Stem range for a file, or the whole name for a folder or a leading-dot file. */
export function renameSelection(name: string, kind: "file" | "folder"): { start: number; end: number } {
  if (kind === "folder") return { start: 0, end: name.length };
  const dot = name.lastIndexOf(".");
  if (dot <= 0) return { start: 0, end: name.length };
  return { start: 0, end: dot };
}

export function destPathForRename(path: string, nextName: string): string {
  const clean = path.replace(/^\/+|\/+$/g, "");
  const slash = clean.lastIndexOf("/");
  const name = nextName.trim();
  return slash === -1 ? name : `${clean.slice(0, slash)}/${name}`;
}
