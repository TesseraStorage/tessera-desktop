import { describe, expect, it } from "vitest";
import { listedFolders } from "./folders";

describe("listedFolders", () => {
  const rows = [
    { entry_kind: "folder" as const, path: "Notes" },
    { entry_kind: "folder" as const, path: "Archive" },
    { entry_kind: "folder" as const, path: "Archive/2026" },
    { entry_kind: "file" as const, path: "photo.jpg" },
  ];

  it("keeps folders and drops the folder being moved", () => {
    expect(listedFolders(rows, ["Archive"], new Set())).toEqual(["Notes"]);
  });

  it("does not list a folder twice", () => {
    expect(listedFolders(rows, [], new Set(["Notes"]))).toEqual(["Archive", "Archive/2026"]);
  });
});
