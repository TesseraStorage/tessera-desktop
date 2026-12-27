import { describe, expect, it } from "vitest";
import { destPathForRename, renameNameError, renameSelection } from "./rename";

describe("renameNameError", () => {
  it("rejects empty, unchanged, dotted, and slashed names in plain language", () => {
    expect(renameNameError("harbor.mp4", "   ")).toBe("Enter a name.");
    expect(renameNameError("harbor.mp4", "harbor.mp4")).toBe("That is already the name.");
    expect(renameNameError("Notes", ".")).toBe("That name can't be used.");
    expect(renameNameError("Notes", "..")).toBe("That name can't be used.");
    expect(renameNameError("Notes", "a/b")).toBe("Names can't contain / or \\.");
    expect(renameNameError("Notes", "a\\b")).toBe("Names can't contain / or \\.");
    expect(renameNameError("harbor.mp4", "clip.mp4")).toBeNull();
  });
});

describe("renameSelection", () => {
  it("selects the stem of a file and the whole name of a folder", () => {
    expect(renameSelection("harbor.mp4", "file")).toEqual({ start: 0, end: 6 });
    expect(renameSelection("archive.tar.gz", "file")).toEqual({ start: 0, end: 11 });
    expect(renameSelection("Notes", "folder")).toEqual({ start: 0, end: 5 });
    expect(renameSelection(".gitignore", "file")).toEqual({ start: 0, end: 10 });
  });
});

describe("destPathForRename", () => {
  it("keeps the item in the same folder under the new name", () => {
    expect(destPathForRename("harbor.mp4", "clip.mp4")).toBe("clip.mp4");
    expect(destPathForRename("Photos/2026/trip.jpg", "cover.jpg")).toBe("Photos/2026/cover.jpg");
    expect(destPathForRename("Project files", "Work")).toBe("Work");
  });
});
