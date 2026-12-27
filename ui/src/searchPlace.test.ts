import { describe, expect, it } from "vitest";
import { parentFolderLabel, parentFolderPath } from "./searchPlace";

describe("parentFolderLabel", () => {
  it("names the top level Files for items with no parent folder", () => {
    expect(parentFolderPath("harbor.mp4")).toBe("");
    expect(parentFolderLabel("harbor.mp4")).toBe("Files");
    expect(parentFolderLabel("Notes")).toBe("Files");
  });

  it("joins nested folders with a spaced slash and never keeps edge slashes", () => {
    expect(parentFolderPath("/Photos/2026/trip.jpg")).toBe("Photos/2026");
    expect(parentFolderLabel("Photos/2026/trip.jpg")).toBe("Photos / 2026");
    expect(parentFolderLabel("Project files/2024/client-delivery/clip.mp4")).toBe(
      "Project files / 2024 / client-delivery",
    );
  });
});
