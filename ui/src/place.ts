/** The last folder, or the last two when the chosen place has a parent. Never a full system path. */
export function shortPlace(path: string): string {
  const parts = path.split(/[/\\]/).filter((part) => part.length > 0 && part !== "." && !/^[A-Za-z]:$/.test(part));
  if (parts.length === 0) return "";
  if (parts.length === 1) return parts[0];
  return `${parts[parts.length - 2]}/${parts[parts.length - 1]}`;
}
