/** @vitest-environment jsdom */
import { afterEach, describe, expect, it } from "vitest";
import {
  readFilesTreeExpanded,
  readFilesTreeOpen,
  resetFilesTreePrefs,
  saveFilesTreeExpanded,
  saveFilesTreeOpen,
} from "./filesTreePrefs";

afterEach(() => {
  resetFilesTreePrefs();
});

describe("Files tree persistence", () => {
  it("starts with no saved expand choice", () => {
    expect(readFilesTreeOpen()).toBeNull();
    expect(readFilesTreeExpanded()).toEqual([]);
  });

  it("remembers expand, collapse, and nested folders", () => {
    saveFilesTreeOpen(true);
    saveFilesTreeExpanded(["Project files"]);
    expect(readFilesTreeOpen()).toBe(true);
    expect(readFilesTreeExpanded()).toEqual(["Project files"]);
    saveFilesTreeOpen(false);
    expect(readFilesTreeOpen()).toBe(false);
  });
});
