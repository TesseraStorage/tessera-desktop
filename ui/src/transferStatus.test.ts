import { describe, expect, it } from "vitest";
import { transferProgress, transferStatus, transferSummary } from "./transferStatus";

describe("transferStatus", () => {
  it("uses one plain phrase for each transfer state", () => {
    expect(transferStatus({ direction: "download", status: "running", bytes_done: 10, bytes_total: 100 })).toBe(
      "Downloading",
    );
    expect(transferStatus({ direction: "download", status: "done", bytes_done: 100, bytes_total: 100 })).toBe("Done");
    expect(transferStatus({ direction: "upload", status: "running", bytes_done: 10, bytes_total: 100 })).toBe("Uploading");
    expect(transferStatus({ direction: "upload", status: "queued", bytes_done: 0, bytes_total: 100 })).toBe("Waiting");
    expect(transferStatus({ direction: "upload", status: "paused", bytes_done: 10, bytes_total: 100 })).toBe("Paused");
    expect(transferStatus({ direction: "upload", status: "failed", bytes_done: 10, bytes_total: 100 })).toBe("Failed");
    expect(transferStatus({ direction: "upload", status: "done", bytes_done: 100, bytes_total: 100 })).toBe("Done");
  });
});

describe("transferProgress", () => {
  it("keeps size and percent on one phrase", () => {
    const eightyMb = 80 * 1024 * 1024;
    const sixEightGb = Math.round(6.8 * 1024 * 1024 * 1024);
    expect(transferProgress({ direction: "upload", bytes_done: eightyMb, bytes_total: sixEightGb, status: "running" })).toBe(
      "80 MB of 6.8 GB · 1%",
    );
  });
});

describe("transferSummary", () => {
  it("summarizes an active upload for the collapsed header", () => {
    const eightyMb = 80 * 1024 * 1024;
    const sixEightGb = Math.round(6.8 * 1024 * 1024 * 1024);
    expect(
      transferSummary([
        { direction: "upload", status: "running", bytes_done: eightyMb, bytes_total: sixEightGb },
      ]),
    ).toBe("Uploading 1 · 1%");
  });
});
