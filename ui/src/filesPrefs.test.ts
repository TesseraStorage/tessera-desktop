/** @vitest-environment jsdom */
import { afterEach, describe, expect, it } from "vitest";
import { readFilesSort, readFilesView, resetFilesPrefs, saveFilesSort, saveFilesView } from "./filesPrefs";

afterEach(() => {
  resetFilesPrefs();
});

describe("Files view and sort persistence", () => {
  it("defaults to grid and name", () => {
    expect(readFilesView()).toBe("grid");
    expect(readFilesSort()).toBe("name");
  });

  it("remembers list view and date sort", () => {
    saveFilesView("list");
    saveFilesSort("updated");
    expect(readFilesView()).toBe("list");
    expect(readFilesSort()).toBe("updated");
  });
});
