import { describe, expect, it } from "vitest";
import {
  entriesAfterFailure,
  filesLoadError,
  filesLoadingCopy,
  filesSyncBanner,
} from "./filesLoad";

const banned = [
  "sqlite",
  "ipc",
  "http",
  "cursor",
  "slabs",
  "sectors",
  "pages",
  "cache",
  "daemon",
  "files.tsx",
  "engine.rs",
];

function assertPlain(text: string) {
  const lower = text.toLowerCase();
  for (const word of banned) {
    expect(lower).not.toContain(word);
  }
}

describe("files loading copy", () => {
  it("says loading before the first files arrive", () => {
    expect(filesLoadingCopy({ entries: null, syncing: true, loaded: 0 })).toBe(
      "Loading your files…",
    );
    expect(filesLoadingCopy({ entries: [], syncing: true, loaded: 0 })).toBe(
      "Loading your files…",
    );
  });

  it("adds a found count while the first listing is still empty on screen", () => {
    expect(filesLoadingCopy({ entries: [], syncing: true, loaded: 300 })).toBe(
      "Loading your files… 300 found",
    );
    expect(filesLoadingCopy({ entries: null, syncing: true, loaded: 12 })).toBe(
      "Loading your files… 12 found",
    );
  });

  it("hides the blocking line once files are already visible", () => {
    expect(
      filesLoadingCopy({
        entries: [{ path: "notes.txt" }],
        syncing: true,
        loaded: 300,
      }),
    ).toBeNull();
  });

  it("shows a quiet syncing banner after files are visible", () => {
    expect(
      filesSyncBanner({
        entries: [{ path: "notes.txt" }],
        syncing: true,
        loaded: 300,
      }),
    ).toBe("Syncing your files… 300 found");
    expect(
      filesSyncBanner({
        entries: [{ path: "notes.txt" }],
        syncing: true,
        loaded: 0,
      }),
    ).toBe("Syncing your files…");
  });

  it("does not keep loading forever after a browse or refresh failure", () => {
    expect(entriesAfterFailure(null)).toEqual([]);
    expect(entriesAfterFailure([{ path: "kept.txt" }])).toEqual([{ path: "kept.txt" }]);
    expect(filesLoadingCopy({ entries: [], syncing: false, loaded: 0 })).toBeNull();
  });

  it("turns a raw failure into a plain retry sentence", () => {
    const message = filesLoadError("database: disk I/O error");
    expect(message).toBe("Tessera couldn't read its saved file list. Try again.");
    assertPlain(message);
    assertPlain(filesLoadingCopy({ entries: null, syncing: true, loaded: 4 }) ?? "");
    assertPlain(
      filesSyncBanner({
        entries: [{ path: "a" }],
        syncing: true,
        loaded: 4,
      }) ?? "",
    );
  });
});
