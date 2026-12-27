/** @vitest-environment jsdom */
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { resetFilesPrefs } from "../filesPrefs";
import { openFolder, resetFolderHistory } from "../library";
import type { Entry, Settings } from "../types";
import { FilesScreen } from "./Files";

const browse = vi.fn();
const invoke = vi.fn();

vi.mock("../api", () => ({
  browse: (...args: unknown[]) => browse(...args),
  invoke: (...args: unknown[]) => invoke(...args),
  listenBulk: async () => () => undefined,
  play: vi.fn(),
  transfers: async () => [],
  versions: async () => [],
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: async () => () => undefined,
}));

vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    onFocusChanged: async () => () => undefined,
  }),
}));

const settings: Settings = {
  theme: "light",
  thumbnails: "remote",
  parallel: 3,
  details: true,
  keep_running: false,
  start_at_login: false,
};

const rootEntries: Entry[] = [
  {
    name: "Notes",
    path: "Notes",
    entry_kind: "folder",
    size: 1280,
    updated: "2026-12-01T15:04:00Z",
    version: 0,
    media: "other",
  },
  {
    name: "harbor.mp4",
    path: "harbor.mp4",
    entry_kind: "file",
    size: 48_000_000,
    updated: "2026-12-05T18:12:00Z",
    object_id: "vid",
    version: 1,
    media: "video_native",
  },
];

const notesEntries: Entry[] = [
  {
    name: "todo.txt",
    path: "Notes/todo.txt",
    entry_kind: "file",
    size: 120,
    updated: "2026-12-02T10:00:00Z",
    object_id: "todo",
    version: 1,
    media: "other",
  },
];

function renderFiles() {
  return render(
    <FilesScreen
      account={null}
      settings={settings}
      onSettings={() => undefined}
      onNotice={() => undefined}
      onAccountRefresh={async () => null}
    />,
  );
}

function refreshCalls() {
  return invoke.mock.calls.filter((call) => call[0] === "refresh").length;
}

function headerSync() {
  return document.querySelector(".toolbar .header-sync");
}

function inlineSyncBanner() {
  return [...document.querySelectorAll(".content .banner")].find((node) =>
    (node.textContent ?? "").includes("Syncing"),
  );
}

async function waitForFiles() {
  await waitFor(() => {
    expect(screen.getByText("harbor.mp4")).toBeTruthy();
  });
}

async function waitForInitialRefresh() {
  await waitForFiles();
  await waitFor(() => {
    expect(refreshCalls()).toBe(1);
  });
}

function hangNextRefresh() {
  let finishRefresh: (() => void) | undefined;
  invoke.mockImplementation(async (cmd: string) => {
    if (cmd === "refresh") {
      await new Promise<void>((resolve) => {
        finishRefresh = resolve;
      });
      return undefined;
    }
    if (cmd === "ensure_thumbs" || cmd === "folder_paths") return [];
    return undefined;
  });
  return () => finishRefresh?.();
}

async function allowFocusRefresh() {
  vi.useFakeTimers();
  await act(async () => {
    await vi.advanceTimersByTimeAsync(15_000);
  });
}

describe("Files sync indicator and refresh triggers", () => {
  beforeEach(() => {
    resetFolderHistory();
    resetFilesPrefs();
    openFolder("");
    browse.mockReset();
    invoke.mockReset();
    browse.mockImplementation(async (prefix: string) => (prefix === "Notes" ? notesEntries : rootEntries));
    invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "refresh") return undefined;
      if (cmd === "ensure_thumbs" || cmd === "folder_paths") return [];
      return undefined;
    });
    window.matchMedia = vi.fn().mockReturnValue({
      matches: false,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    });
    window.ResizeObserver = class {
      observe() {}
      unobserve() {}
      disconnect() {}
    } as typeof ResizeObserver;
  });

  afterEach(() => {
    cleanup();
    openFolder("");
    vi.useRealTimers();
  });

  it("keeps a fast refresh after the first load completely silent", async () => {
    renderFiles();
    await waitForInitialRefresh();
    const finishRefresh = hangNextRefresh();
    await allowFocusRefresh();

    await act(async () => {
      window.dispatchEvent(new Event("focus"));
    });
    expect(refreshCalls()).toBe(2);
    expect(headerSync()).toBeNull();
    expect(inlineSyncBanner()).toBeUndefined();
    expect(screen.queryByText(/Syncing/)).toBeNull();

    await act(async () => {
      finishRefresh();
      await Promise.resolve();
    });
    expect(headerSync()).toBeNull();
    expect(inlineSyncBanner()).toBeUndefined();
  });

  it("shows a compact header indicator only after a slow refresh, then hides it", async () => {
    renderFiles();
    await waitForInitialRefresh();
    const finishRefresh = hangNextRefresh();
    await allowFocusRefresh();

    await act(async () => {
      window.dispatchEvent(new Event("focus"));
    });
    expect(refreshCalls()).toBe(2);
    expect(headerSync()).toBeNull();
    expect(inlineSyncBanner()).toBeUndefined();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1499);
    });
    expect(headerSync()).toBeNull();
    expect(inlineSyncBanner()).toBeUndefined();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    const indicator = headerSync();
    expect(indicator).toBeTruthy();
    expect(indicator?.textContent).toMatch(/Syncing/);
    expect(indicator?.closest(".toolbar")).toBeTruthy();
    expect(inlineSyncBanner()).toBeUndefined();
    expect(document.querySelector(".content .banner.progress")).toBeNull();

    await act(async () => {
      finishRefresh();
      await Promise.resolve();
    });
    expect(headerSync()).toBeNull();
  });

  it("does not refresh when switching folders", async () => {
    renderFiles();
    await waitForInitialRefresh();

    await act(async () => {
      screen.getByText("Notes").dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
    });

    await waitFor(() => {
      expect(screen.getByText("todo.txt")).toBeTruthy();
    });
    expect(refreshCalls()).toBe(1);
  });

  it("skips a window refocus within 15 seconds and refreshes after that", async () => {
    renderFiles();
    await waitForInitialRefresh();

    await act(async () => {
      window.dispatchEvent(new Event("focus"));
    });
    expect(refreshCalls()).toBe(1);

    await allowFocusRefresh();
    await act(async () => {
      window.dispatchEvent(new Event("focus"));
    });
    expect(refreshCalls()).toBe(2);
  });

  it("lets Retry refresh immediately and keeps the error banner", async () => {
    invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "refresh") {
        throw new Error("Couldn't load your files. Try again.");
      }
      if (cmd === "ensure_thumbs" || cmd === "folder_paths") return [];
      return undefined;
    });
    browse.mockResolvedValue([]);

    renderFiles();
    await waitFor(() => {
      expect(screen.getByText("Couldn't load your files. Try again.")).toBeTruthy();
    });
    expect(screen.getByRole("button", { name: "Retry" })).toBeTruthy();
    expect(refreshCalls()).toBe(1);

    invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "refresh") return undefined;
      if (cmd === "ensure_thumbs" || cmd === "folder_paths") return [];
      return undefined;
    });
    browse.mockImplementation(async () => rootEntries);

    await act(async () => {
      screen.getByRole("button", { name: "Retry" }).click();
    });
    await waitFor(() => {
      expect(refreshCalls()).toBe(2);
    });
    await waitFor(() => {
      expect(screen.queryByText("Couldn't load your files. Try again.")).toBeNull();
      expect(screen.getByText("harbor.mp4")).toBeTruthy();
    });
  });
});
