import { describe, expect, it } from "vitest";
import { transferFileName, transferFolderLabel } from "./transferPlace";

describe("transfer labels", () => {
  it("shows the file name and a friendly folder", () => {
    expect(transferFileName("holiday/clip2.webm")).toBe("clip2.webm");
    expect(transferFolderLabel("holiday/clip2.webm")).toBe("holiday");
    expect(transferFileName("harbor.mp4")).toBe("harbor.mp4");
    expect(transferFolderLabel("harbor.mp4")).toBe("Files");
  });
});
