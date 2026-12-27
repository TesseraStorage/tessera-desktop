/** Parent folder path for a library item, without leading or trailing slashes. */
export function parentFolderPath(path: string): string {
  const clean = path.replace(/^\/+|\/+$/g, "");
  const slash = clean.lastIndexOf("/");
  return slash === -1 ? "" : clean.slice(0, slash);
}

/** User-facing folder label for a search hit. Top-level items live in Files. */
export function parentFolderLabel(path: string): string {
  const parent = parentFolderPath(path);
  if (!parent) return "Files";
  return parent.split("/").filter(Boolean).join(" / ");
}
