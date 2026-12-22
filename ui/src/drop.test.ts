import { describe, expect, it } from "vitest";
import {
  acceptFileDrop,
  dropClientPoint,
  dropPlatform,
  externalDropAllowed,
  readDropFolder,
  uploadFolderForDrop,
} from "./drop";
import { beginInternalDrag, endInternalDrag, internalDragBlocksUpload } from "./drag";

function tagged(folder: string) {
  return {
    closest(selector: string) {
      return selector === "[data-drop-folder]" ? this : null;
    },
    getAttribute(name: string) {
      return name === "data-drop-folder" ? folder : null;
    },
  };
}

describe("file drops", () => {
  it("scales physical drop positions to CSS pixels on every platform", () => {
    const position = { x: 400, y: 220 };
    expect(dropClientPoint(position, 2, "macos")).toEqual({ x: 200, y: 110 });
    expect(dropClientPoint(position, 2, "linux")).toEqual({ x: 200, y: 110 });
    expect(dropClientPoint(position, 2, "windows")).toEqual({ x: 200, y: 110 });
    expect(dropClientPoint(position, 1, "macos")).toEqual(position);
    expect(dropPlatform("Mozilla/5.0 (Macintosh; Intel Mac OS X)")).toBe("macos");
    expect(dropPlatform("Mozilla/5.0 (Windows NT 10.0)")).toBe("windows");
    expect(dropPlatform("Mozilla/5.0 (X11; Linux x86_64)")).toBe("linux");
  });

  it("uploads into the folder under the pointer, otherwise the open folder", () => {
    const folder = tagged("Movies/Classics");
    const label = { closest: (sel: string) => folder.closest(sel), getAttribute: () => null };
    expect(readDropFolder(label)).toBe("Movies/Classics");
    expect(uploadFolderForDrop(readDropFolder(label), "Movies")).toBe("Movies/Classics");

    const root = tagged("");
    expect(readDropFolder(root)).toBe("");
    expect(uploadFolderForDrop("", "Movies")).toBe("");

    const file = { closest: () => null, getAttribute: () => null };
    expect(readDropFolder(file)).toBeNull();
    expect(uploadFolderForDrop(readDropFolder(file), "Movies")).toBe("Movies");
  });

  it("accepts one drop when the window and the page both report it", () => {
    const first = acceptFileDrop(["/tmp/a.mp4"], 1_000, null);
    expect(first.accept).toBe(true);
    const again = acceptFileDrop(["/tmp/a.mp4"], 1_200, first.recent);
    expect(again.accept).toBe(false);
    const later = acceptFileDrop(["/tmp/a.mp4"], 2_000, again.recent);
    expect(later.accept).toBe(true);
    expect(acceptFileDrop([], 2_100, later.recent).accept).toBe(false);
  });

  it("does not upload when the drag started inside the app", () => {
    beginInternalDrag(["Z"]);
    expect(internalDragBlocksUpload()).toBe(true);
    expect(externalDropAllowed(internalDragBlocksUpload())).toBe(false);
    endInternalDrag();
    expect(internalDragBlocksUpload()).toBe(true);
    expect(internalDragBlocksUpload(Date.now() + 1500)).toBe(false);
    expect(externalDropAllowed(false)).toBe(true);
  });
});
