/** @vitest-environment jsdom */
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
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

const searchHits: Entry[] = [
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
  {
    name: "clip.mp4",
    path: "Photos/2026/clip.mp4",
    entry_kind: "file",
    size: 12_000_000,
    updated: "2026-12-11T12:48:00Z",
    object_id: "clip",
    version: 1,
    media: "video_native",
  },
  {
    name: "Notes",
    path: "Notes",
    entry_kind: "folder",
    size: 1280,
    updated: "2026-12-01T15:04:00Z",
    version: 0,
    media: "other",
  },
];

function manyEntries(count: number): Entry[] {
  return Array.from({ length: count }, (_, index) => ({
    name: `item-${index + 1}`,
    path: `item-${index + 1}`,
    entry_kind: "folder" as const,
    size: 1000,
    updated: "2026-12-11T12:00:00Z",
    version: 0,
    media: "other" as const,
  }));
}

function renderFiles(onNotice = vi.fn()) {
  return render(
    <FilesScreen
      account={null}
      settings={settings}
      onSettings={() => undefined}
      onNotice={onNotice}
      onAccountRefresh={async () => null}
    />,
  );
}

function mockViewport() {
  Object.defineProperty(HTMLElement.prototype, "clientHeight", {
    configurable: true,
    get() {
      if ((this as HTMLElement).classList?.contains("content")) return 640;
      return 0;
    },
  });
  Object.defineProperty(HTMLElement.prototype, "clientWidth", {
    configurable: true,
    get() {
      if ((this as HTMLElement).classList?.contains("content")) return 860;
      if ((this as HTMLElement).classList?.contains("grid") || (this as HTMLElement).classList?.contains("list")) return 820;
      return 0;
    },
  });
}

describe("Files search, rename, and virtualization", () => {
  beforeEach(() => {
    resetFolderHistory();
    resetFilesPrefs();
    openFolder("");
    browse.mockReset();
    invoke.mockReset();
    browse.mockImplementation(async (prefix: string, query: string) => {
      if (query.trim()) return searchHits.filter((entry) => entry.name.toLowerCase().includes(query.trim().toLowerCase()) || entry.path.toLowerCase().includes(query.trim().toLowerCase()));
      if (prefix === "Notes") return notesEntries;
      return rootEntries;
    });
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
      callback: ResizeObserverCallback;
      constructor(callback: ResizeObserverCallback) {
        this.callback = callback;
      }
      observe() {
        this.callback([] as unknown as ResizeObserverEntry[], this as unknown as ResizeObserver);
      }
      unobserve() {}
      disconnect() {}
    } as typeof ResizeObserver;
    mockViewport();
  });

  afterEach(() => {
    cleanup();
    resetFolderHistory();
    resetFilesPrefs();
    openFolder("");
  });

  it("shows each search hit's parent folder in the grid and the list", async () => {
    renderFiles();
    await waitFor(() => expect(screen.getByText("harbor.mp4")).toBeTruthy());

    fireEvent.change(screen.getByPlaceholderText("Search"), { target: { value: "clip" } });
    await waitFor(() => expect(screen.getByText("clip.mp4")).toBeTruthy());
    expect(document.querySelector(".tile .place")?.textContent).toBe("Photos / 2026");
    expect(document.querySelector(".tile .place")?.getAttribute("title")).toBe("Photos / 2026");

    fireEvent.change(screen.getByPlaceholderText("Search"), { target: { value: "harbor" } });
    await waitFor(() => expect(document.querySelector(".tile .place")?.textContent).toBe("Files"));

    fireEvent.click(screen.getByRole("button", { name: "List" }));
    await waitFor(() => expect(document.querySelector(".list-row")).toBeTruthy());
    expect(document.querySelector(".list-row .place")?.textContent).toBe("Files");
  });

  it("clears search when a folder, breadcrumb, or the same library folder is opened", async () => {
    renderFiles();
    await waitFor(() => expect(screen.getByText("Notes")).toBeTruthy());
    fireEvent.change(screen.getByPlaceholderText("Search"), { target: { value: "note" } });
    await waitFor(() => expect((screen.getByPlaceholderText("Search") as HTMLInputElement).value).toBe("note"));

    fireEvent.doubleClick(screen.getByText("Notes"));
    await waitFor(() => expect(screen.getByText("todo.txt")).toBeTruthy());
    expect((screen.getByPlaceholderText("Search") as HTMLInputElement).value).toBe("");

    fireEvent.change(screen.getByPlaceholderText("Search"), { target: { value: "todo" } });
    await waitFor(() => expect((screen.getByPlaceholderText("Search") as HTMLInputElement).value).toBe("todo"));
    fireEvent.click(screen.getByRole("button", { name: "Files" }));
    await waitFor(() => expect(screen.getByText("harbor.mp4")).toBeTruthy());
    expect((screen.getByPlaceholderText("Search") as HTMLInputElement).value).toBe("");

    fireEvent.change(screen.getByPlaceholderText("Search"), { target: { value: "harbor" } });
    await waitFor(() => expect((screen.getByPlaceholderText("Search") as HTMLInputElement).value).toBe("harbor"));
    act(() => openFolder(""));
    await waitFor(() => expect((screen.getByPlaceholderText("Search") as HTMLInputElement).value).toBe(""));
  });

  it("renames the selected file from F2 and the context menu", async () => {
    const onNotice = vi.fn();
    let current = [...rootEntries];
    browse.mockImplementation(async () => current);
    invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "refresh") return undefined;
      if (cmd === "ensure_thumbs" || cmd === "folder_paths") return [];
      if (cmd === "rename_path") {
        const from = String(args?.from ?? "");
        const to = String(args?.to ?? "");
        current = current.map((entry) => entry.path === from ? { ...entry, path: to, name: to.split("/").pop() ?? to } : entry);
        return undefined;
      }
      return undefined;
    });

    renderFiles(onNotice);
    await waitFor(() => expect(screen.getByText("harbor.mp4")).toBeTruthy());
    fireEvent.click(screen.getByText("harbor.mp4"));
    fireEvent.keyDown(window, { key: "F2" });
    const dialog = await screen.findByRole("dialog", { name: "Rename" });
    const input = screen.getByLabelText("Name") as HTMLInputElement;
    expect(input.value).toBe("harbor.mp4");
    fireEvent.change(input, { target: { value: "clip.mp4" } });
    fireEvent.click(dialog.querySelector("button.btn.primary") as HTMLButtonElement);
    await waitFor(() => expect(screen.getAllByText("clip.mp4").length).toBeGreaterThan(0));
    expect(invoke).toHaveBeenCalledWith("rename_path", { from: "harbor.mp4", to: "clip.mp4" });
    expect(dialog).toBeTruthy();

    fireEvent.contextMenu(screen.getByText("Notes"));
    fireEvent.click(screen.getByRole("menuitem", { name: "Rename" }));
    const folderInput = screen.getByLabelText("Name") as HTMLInputElement;
    expect(folderInput.value).toBe("Notes");
    fireEvent.change(folderInput, { target: { value: "a/b" } });
    fireEvent.click(screen.getByRole("dialog", { name: "Rename" }).querySelector("button.btn.primary") as HTMLButtonElement);
    expect(onNotice).toHaveBeenCalledWith("Names can't contain / or \\.");
  });

  it("shows a plain notice when rename fails", async () => {
    const onNotice = vi.fn();
    invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "refresh") return undefined;
      if (cmd === "ensure_thumbs" || cmd === "folder_paths") return [];
      if (cmd === "rename_path") throw new Error("os error 13");
      return undefined;
    });
    renderFiles(onNotice);
    await waitFor(() => expect(screen.getByText("harbor.mp4")).toBeTruthy());
    fireEvent.click(screen.getByText("harbor.mp4"));
    fireEvent.keyDown(window, { key: "F2" });
    await screen.findByRole("dialog", { name: "Rename" });
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "clip.mp4" } });
    fireEvent.click(screen.getByRole("dialog", { name: "Rename" }).querySelector("button.btn.primary") as HTMLButtonElement);
    await waitFor(() => expect(onNotice).toHaveBeenCalled());
    expect(String(onNotice.mock.calls.at(-1)?.[0])).not.toMatch(/os error/i);
  });

  it("mounts only a bounded set of tiles for a 5,000 item folder", async () => {
    browse.mockImplementation(async () => manyEntries(5000));
    renderFiles();
    await waitFor(() => expect(screen.getByText("item-1")).toBeTruthy());
    const tiles = document.querySelectorAll(".tile");
    expect(tiles.length).toBeGreaterThan(0);
    expect(tiles.length).toBeLessThan(120);
    expect(screen.queryByText("item-5000")).toBeNull();
  });

  it("uses one tab stop and moves focus with arrow keys", async () => {
    browse.mockImplementation(async () => manyEntries(40));
    renderFiles();
    await waitFor(() => expect(screen.getByText("item-1")).toBeTruthy());
    const items = [...document.querySelectorAll<HTMLElement>(".tile")];
    expect(items.filter((node) => node.tabIndex === 0)).toHaveLength(1);
    expect(items.filter((node) => node.tabIndex === -1).length).toBe(items.length - 1);
    items[0].focus();
    fireEvent.keyDown(window, { key: "ArrowRight" });
    await waitFor(() => expect(document.activeElement?.getAttribute("aria-label")).toBe("item-2"));
    fireEvent.keyDown(window, { key: "ArrowDown" });
    await waitFor(() => expect(document.activeElement?.getAttribute("aria-label")).toMatch(/item-/));
    fireEvent.keyDown(window, { key: "Home" });
    await waitFor(() => expect(document.activeElement?.getAttribute("aria-label")).toBe("item-1"));
    fireEvent.keyDown(window, { key: "End" });
    await waitFor(() => expect(document.activeElement?.getAttribute("aria-label")).toBe("item-40"));
  });

  it("keeps a file tab stop after the active item is scrolled out of view", async () => {
    browse.mockImplementation(async () => manyEntries(5000));
    renderFiles();
    await waitFor(() => expect(screen.getByText("item-1")).toBeTruthy());
    const content = document.querySelector(".content") as HTMLDivElement;
    content.scrollTop = 80_000;
    fireEvent.scroll(content);
    await waitFor(() => {
      const tiles = [...document.querySelectorAll<HTMLElement>(".tile")];
      expect(tiles.length).toBeGreaterThan(0);
      expect(tiles.some((node) => node.getAttribute("aria-label") === "item-1")).toBe(false);
      expect(tiles.filter((node) => node.tabIndex === 0)).toHaveLength(1);
    });
  });

  it("does not steal arrow keys when focus is outside the file area", async () => {
    browse.mockImplementation(async () => manyEntries(40));
    renderFiles();
    await waitFor(() => expect(screen.getByText("item-1")).toBeTruthy());
    const search = screen.getByPlaceholderText("Search");
    search.focus();
    fireEvent.keyDown(search, { key: "ArrowDown" });
    expect(document.activeElement).toBe(search);
    const details = screen.getByRole("button", { name: "Details" });
    details.focus();
    fireEvent.keyDown(details, { key: "ArrowDown" });
    expect(document.activeElement).toBe(details);
  });
});
