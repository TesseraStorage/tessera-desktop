import { describe, expect, it } from "vitest";
import { transferStatus } from "./transferStatus";

describe("transferStatus", () => {
  it("says Downloading while a download is moving", () => {
    expect(transferStatus({ direction: "download", status: "running", bytes_done: 10, bytes_total: 100 })).toBe(
      "Downloading",
    );
    expect(transferStatus({ direction: "download", status: "done", bytes_done: 100, bytes_total: 100 })).toBe(
      "Downloaded",
    );
    expect(transferStatus({ direction: "upload", status: "running", bytes_done: 10, bytes_total: 100 })).toBe(
      "Upload · Sending",
    );
  });
});
