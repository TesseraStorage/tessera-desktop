/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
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
    sha256: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    version: 1,
    media: "video_native",
  },
  {
    name: "field.jpg",
    path: "field.jpg",
    entry_kind: "file",
    size: 2_400_000,
    updated: "2026-11-20T09:00:00Z",
    object_id: "img",
    version: 1,
    media: "image",
  },
];

function renderFiles(onSettings = vi.fn()) {
  return render(
    <FilesScreen
      account={null}
      settings={settings}
      onSettings={onSettings}
      onNotice={() => undefined}
      onAccountRefresh={async () => null}
    />,
  );
}

describe("Files polish", () => {
  beforeEach(() => {
    resetFolderHistory();
    resetFilesPrefs();
    openFolder("");
    browse.mockReset();
    invoke.mockReset();
    browse.mockImplementation(async (prefix: string) => (prefix === "Notes" ? [] : rootEntries));
    invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "refresh") return undefined;
      if (cmd === "ensure_thumbs" || cmd === "folder_paths") return [];
      if (cmd === "host_os") return "linux";
      if (cmd === "trash_paths") return { failed: [], done: 1, total: 1 };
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
    resetFolderHistory();
    resetFilesPrefs();
    openFolder("");
  });

  it("shows Ctrl K, hides the file fingerprint, and titles truncated names", async () => {
    renderFiles();
    await waitFor(() => expect(screen.getByText("harbor.mp4")).toBeTruthy());
    expect(screen.getByText("Ctrl K")).toBeTruthy();
    fireEvent.click(screen.getByText("harbor.mp4"));
    const details = screen.getByRole("complementary", { name: "Details" });
    expect(details.textContent).not.toMatch(/fingerprint/i);
    expect(details.textContent).not.toMatch(/aaaaaaaaaaaaaaaa/);
    expect(screen.getByText("harbor.mp4", { selector: "strong" }).getAttribute("title")).toBe("harbor.mp4");
  });

  it("lets Details receive a click immediately after selecting a file", async () => {
    const onSettings = vi.fn();
    renderFiles(onSettings);
    await waitFor(() => expect(screen.getByText("harbor.mp4")).toBeTruthy());
    fireEvent.click(screen.getByText("harbor.mp4"));
    fireEvent.click(screen.getByRole("button", { name: "Rename" }));
    expect(screen.getByRole("dialog", { name: "Rename" })).toBeTruthy();
  });

  it("opens preview with Space and does not trash on bare Backspace", async () => {
    renderFiles();
    await waitFor(() => expect(screen.getByText("field.jpg")).toBeTruthy());
    fireEvent.click(screen.getByText("field.jpg"));
    fireEvent.keyDown(window, { key: " ", code: "Space" });
    await waitFor(() => expect(screen.getByRole("dialog", { name: "field.jpg" })).toBeTruthy());
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "field.jpg" })).toBeNull());
    fireEvent.click(screen.getByText("harbor.mp4"));
    fireEvent.keyDown(window, { key: "Backspace" });
    expect(invoke).not.toHaveBeenCalledWith("trash_paths", expect.anything());
    fireEvent.keyDown(window, { key: "Delete" });
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("trash_paths", expect.anything()));
  });

  it("extends selection with Shift+Arrow", async () => {
    renderFiles();
    await waitFor(() => expect(screen.getByText("Notes")).toBeTruthy());
    const first = document.querySelector<HTMLElement>(".tile");
    first?.focus();
    fireEvent.keyDown(window, { key: "ArrowRight", shiftKey: true });
    await waitFor(() => expect(screen.getByRole("toolbar", { name: "Selection" }).textContent).toMatch(/2 selected/));
  });

  it("clamps and keyboard-navigates the context menu", async () => {
    renderFiles();
    await waitFor(() => expect(screen.getByText("harbor.mp4")).toBeTruthy());
    fireEvent.contextMenu(screen.getByText("harbor.mp4"), { clientX: 5000, clientY: 5000 });
    const menu = await screen.findByRole("menu");
    const box = menu.getBoundingClientRect();
    expect(box.right).toBeLessThanOrEqual(window.innerWidth);
    expect(box.bottom).toBeLessThanOrEqual(window.innerHeight);
    fireEvent.keyDown(window, { key: "ArrowDown" });
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());
  });
});
