import { describe, expect, it } from "vitest";
import { isBackgroundTransfer, visibleTransfers } from "./transfers";

describe("visibleTransfers", () => {
  it("drops thumbnail uploads from the list, the count, and anything that would toast", () => {
    const jobs = [
      { id: "1", remote_path: "holiday/clip1.mp4" },
      { id: "2", remote_path: ".tessera-thumbs/v1/0093e1ceb050c584a3e1.jpg" },
      { id: "3", remote_path: "holiday/clip2.webm" },
      { id: "4", remote_path: "album/.tessera-thumbs/v1/abc.jpg" },
    ];
    expect(isBackgroundTransfer(".tessera-thumbs/v1/abc.jpg")).toBe(true);
    expect(visibleTransfers(jobs).map((job) => job.remote_path)).toEqual([
      "holiday/clip1.mp4",
      "holiday/clip2.webm",
    ]);
  });
});
