/** @vitest-environment jsdom */
import { render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { resetFilesPrefs } from "../filesPrefs";
import { resetFolderHistory } from "../library";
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

describe("Files catalog errors", () => {
  beforeEach(() => {
    resetFolderHistory();
    resetFilesPrefs();
    browse.mockReset();
    invoke.mockReset();
    browse.mockResolvedValue([]);
    invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "refresh") {
        throw new Error("Couldn't load your files. Try again.");
      }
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

  it("keeps the refresh error and Retry button after an empty browse", async () => {
    render(
      <FilesScreen
        account={null}
        settings={{ theme: "light", thumbnails: "remote", parallel: 3, details: true, keep_running: false, start_at_login: false }}
        onSettings={() => undefined}
        onNotice={() => undefined}
        onAccountRefresh={async () => null}
      />,
    );

    await waitFor(() => {
      expect(screen.getByText("Couldn't load your files. Try again.")).toBeTruthy();
    });
    expect(screen.getByRole("button", { name: "Retry" })).toBeTruthy();
    expect(screen.queryByText("This folder is empty")).toBeNull();
  });
});
