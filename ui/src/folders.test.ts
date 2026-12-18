import { describe, expect, it } from "vitest";
import {
  ancestorFolders,
  buildFolderTree,
  foldersAboveFiles,
  listedFolders,
  prefixAfterMove,
  prefixAfterRemoval,
} from "./folders";
import { pathsToMove } from "./drag";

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

describe("buildFolderTree", () => {
  it("nests folders, fills in a missing parent, and sorts siblings by name", () => {
    const tree = buildFolderTree(["Notes", "Archive/2026", "Photos", "Notes"]);
    expect(tree.map((node) => node.name)).toEqual(["Archive", "Notes", "Photos"]);
    expect(tree[0].children.map((node) => node.path)).toEqual(["Archive/2026"]);
    expect(tree[1].children).toEqual([]);
  });

  it("lists the folders that must be open to show a nested folder", () => {
    expect(ancestorFolders("Archive/2026/May")).toEqual(["Archive", "Archive/2026"]);
    expect(ancestorFolders("Notes")).toEqual([]);
  });
});

describe("foldersAboveFiles", () => {
  it("keeps folders above files and keeps each group's order", () => {
    const rows = [
      { entry_kind: "file", name: "b" },
      { entry_kind: "folder", name: "Zoo" },
      { entry_kind: "file", name: "a" },
      { entry_kind: "folder", name: "Notes" },
    ];
    expect(foldersAboveFiles(rows).map((row) => row.name)).toEqual(["Zoo", "Notes", "b", "a"]);
  });
});

describe("folder location after a change", () => {
  it("follows the open folder when it moves", () => {
    expect(prefixAfterMove("Notes/May", ["Notes"], "Archive")).toBe("Archive/Notes/May");
    expect(prefixAfterMove("Photos", ["Notes"], "Archive")).toBe("Photos");
  });

  it("steps out of a folder that was removed", () => {
    expect(prefixAfterRemoval("Notes/May", ["Notes"])).toBe("");
    expect(prefixAfterRemoval("Archive/2026", ["Archive/2026"])).toBe("Archive");
    expect(prefixAfterRemoval("Photos", ["Notes"])).toBe("Photos");
  });
});

describe("pathsToMove", () => {
  it("drops a folder dropped on itself, on its parent, or into its own child", () => {
    expect(pathsToMove(["Notes", "harbor.mp4"], "Archive")).toEqual(["Notes", "harbor.mp4"]);
    expect(pathsToMove(["Notes"], "Notes")).toEqual([]);
    expect(pathsToMove(["Notes"], "Notes/May")).toEqual([]);
    expect(pathsToMove(["Notes/May/day.txt"], "Notes/May")).toEqual([]);
    expect(pathsToMove(["harbor.mp4"], "")).toEqual([]);
    expect(pathsToMove(["Notes/day.txt"], "")).toEqual(["Notes/day.txt"]);
  });
});
