import { afterEach, describe, expect, it } from "vitest";
import { canGoBack, canGoForward, currentFolder, goBack, goForward, openFolder, resetFolderHistory } from "./library";

afterEach(() => {
  resetFolderHistory();
});

describe("folder history", () => {
  it("walks back and forward through opened folders", () => {
    openFolder("Notes");
    openFolder("Notes/Drafts");
    expect(currentFolder()).toBe("Notes/Drafts");
    expect(canGoBack()).toBe(true);
    expect(goBack()).toBe(true);
    expect(currentFolder()).toBe("Notes");
    expect(goBack()).toBe(true);
    expect(currentFolder()).toBe("");
    expect(canGoBack()).toBe(false);
    expect(goForward()).toBe(true);
    expect(currentFolder()).toBe("Notes");
    expect(canGoForward()).toBe(true);
  });

  it("drops the forward stack after a new folder is opened", () => {
    openFolder("Notes");
    goBack();
    openFolder("Photos");
    expect(canGoForward()).toBe(false);
    expect(currentFolder()).toBe("Photos");
  });
});
