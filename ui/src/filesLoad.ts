import { plainNotice } from "./plain";

export type FilesLoadState = {
  entries: unknown[] | null;
  syncing: boolean;
  loaded: number;
  initial: boolean;
};

export function filesLoadingCopy(state: FilesLoadState): string | null {
  if (state.entries === null || (state.initial && state.syncing && state.entries.length === 0)) {
    return state.loaded > 0
      ? `Loading your files… ${state.loaded} found`
      : "Loading your files…";
  }
  return null;
}

export function filesSyncBanner(state: FilesLoadState): string | null {
  if (state.syncing && state.entries && state.entries.length > 0) {
    return state.loaded > 0
      ? `Syncing your files… ${state.loaded} found`
      : "Syncing your files…";
  }
  return null;
}

export function entriesAfterFailure<T>(entries: T[] | null): T[] {
  return entries ?? [];
}

export function filesLoadError(err: unknown): string {
  const text = err instanceof Error ? err.message : String(err);
  return plainNotice(text);
}

/** A successful local browse must not hide a refresh failure. */
export function keepRefreshError(
  refreshError: string | null,
  browseError: string | null,
): string | null {
  return refreshError ?? browseError;
}

export function browseResultIsCurrent(
  requestId: number,
  latestId: number,
  requestPrefix: string,
  currentPrefix: string,
): boolean {
  return requestId === latestId && requestPrefix === currentPrefix;
}
