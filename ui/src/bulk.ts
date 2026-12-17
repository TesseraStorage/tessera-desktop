export interface BulkReport {
  failed?: string[];
  done?: number;
  total?: number;
}

export interface BulkTick {
  key: string;
  removed: boolean;
  done: number;
  total: number;
}

export function emptyTrashConfirm(count: number): string {
  const items = count === 1 ? "1 item" : `${count} items`;
  return `Permanently delete ${items} in the trash? This can't be undone.`;
}

export function emptyingTrash(done: number, total: number): string {
  return `Emptying trash… ${done} of ${total}`;
}

export function emptyTrashResult(failed: number, total: number): string {
  if (failed <= 0) return "Trash emptied.";
  if (failed >= total) {
    return failed === 1
      ? "Couldn't delete that item. It is still in Trash."
      : "Couldn't delete those items. They are still in Trash.";
  }
  return failed === 1
    ? "1 item could not be deleted. It is still in Trash."
    : `${failed} items could not be deleted. They are still in Trash.`;
}

export function activityLabel(label: string, done: number, total: number): string {
  return `${label}… ${done} of ${total}`;
}

export function trashResult(failed: number, total: number): string {
  if (failed <= 0) {
    return total === 1 ? "Moved 1 item to Trash." : `Moved ${total} items to Trash.`;
  }
  if (failed >= total) {
    return total === 1
      ? "Couldn't move that item to Trash. It is still here."
      : "Couldn't move those items to Trash. They are still here.";
  }
  return failed === 1
    ? "1 item could not be moved to Trash. It is still here."
    : `${failed} items could not be moved to Trash. They are still here.`;
}

export function moveResult(failed: number, total: number): string {
  if (failed <= 0) {
    return total === 1 ? "Moved 1 item." : `Moved ${total} items.`;
  }
  if (failed >= total) {
    return total === 1
      ? "Couldn't move that item. It is still here."
      : "Couldn't move those items. They are still here.";
  }
  return failed === 1
    ? "1 item could not be moved. It is still here."
    : `${failed} items could not be moved. They are still here.`;
}

export function plainNotice(message: string, fallback: string): string {
  const lower = message.toLowerCase();
  if (
    !message.trim() ||
    lower.includes("not found") ||
    lower.includes("database") ||
    lower.includes("app error") ||
    lower.includes("panic") ||
    message.includes("{") ||
    message.includes("::")
  ) {
    return fallback;
  }
  return message;
}

export function withoutPaths<T extends { path: string }>(entries: T[], paths: string[]): T[] {
  const hide = new Set(paths);
  return entries.filter((entry) => !hide.has(entry.path));
}

export function withoutIds<T extends { object_id?: string }>(entries: T[], ids: string[]): T[] {
  const hide = new Set(ids);
  return entries.filter((entry) => !entry.object_id || !hide.has(entry.object_id));
}

export function mergeBack<T extends { path: string }>(current: T[], hidden: T[], failed: string[]): T[] {
  const back = new Set(failed);
  const seen = new Set(current.map((entry) => entry.path));
  const restored = hidden.filter((entry) => back.has(entry.path) && !seen.has(entry.path));
  return [...current, ...restored];
}
