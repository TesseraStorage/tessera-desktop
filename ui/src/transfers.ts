/** Thumbnail saves use a reserved path and are not shown as transfers. */
export function isBackgroundTransfer(path: string): boolean {
  const normalized = path.replaceAll("\\", "/").replace(/^\/+|\/+$/g, "");
  return (
    normalized === ".tessera-thumbs" ||
    normalized.startsWith(".tessera-thumbs/") ||
    normalized.includes("/.tessera-thumbs/")
  );
}

export function visibleTransfers<T extends { remote_path: string }>(jobs: T[]): T[] {
  return jobs.filter((job) => !isBackgroundTransfer(job.remote_path));
}
