import { plainNotice } from "./plain";

export type FilesLoadState = {
  entries: unknown[] | null;
  syncing: boolean;
  loaded: number;
  initial: boolean;
  slow?: boolean;
};

export const FOCUS_REFRESH_MS = 15_000;
export const SLOW_REFRESH_MS = 1_500;

export function shouldRefreshOnFocus(lastRefreshAt: number, now = Date.now()): boolean {
  return lastRefreshAt <= 0 || now - lastRefreshAt >= FOCUS_REFRESH_MS;
}

export function filesLoadingCopy(state: FilesLoadState): string | null {
  if (state.entries === null || (state.initial && state.syncing && state.entries.length === 0)) {
    return state.loaded > 0
      ? `Loading your files… ${state.loaded} found`
      : "Loading your files…";
  }
  return null;
}

export function filesHeaderSync(state: FilesLoadState): string | null {
  const visible = !!state.entries && state.entries.length > 0;
  const initialStreaming = state.initial && state.syncing && visible;
  const slowRefresh = !!state.slow && state.syncing;
  if (!initialStreaming && !slowRefresh) return null;
  return state.loaded > 0 ? `Syncing… ${state.loaded} found` : "Syncing…";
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
