/** Last path segment, for a transfer row title. */
export function transferFileName(path: string): string {
  const parts = path.split(/[/\\]/).filter(Boolean);
  return parts[parts.length - 1] || path;
}

/** Friendly folder label for a transfer. Top-level files live in Files. */
export function transferFolderLabel(path: string): string {
  const parts = path.split(/[/\\]/).filter(Boolean);
  if (parts.length <= 1) return "Files";
  return parts.slice(0, -1).join(" / ");
}
