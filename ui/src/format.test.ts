import { describe, expect, it } from "vitest";
import { formatBytes, formatDaysLeft, formatDaysLeftNote } from "./format";

describe("formatBytes", () => {
  it("uses binary units", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(1536)).toBe("1.5 KB");
    expect(formatBytes(40 * 1024 * 1024)).toBe("40 MB");
  });
});

describe("formatDaysLeft", () => {
  it("shows years, months, and days, and stops at the CLI's ten-year cutoff", () => {
    expect(formatDaysLeft(9)).toBe("9 days");
    expect(formatDaysLeft(1)).toBe("1 day");
    expect(formatDaysLeft(132)).toBe("4 months, 12 days");
    expect(formatDaysLeft(365 + 90)).toBe("1 year, 3 months");
    expect(formatDaysLeft(365 + 30 + 1)).toBe("1 year, 1 month, 1 day");
    expect(formatDaysLeft(18.2)).toBe("18 days");
    expect(formatDaysLeft(3650)).toBe("10 years");
    expect(formatDaysLeft(3650.9)).toBe("10 years");
    expect(formatDaysLeft(3651)).toBe("More than 10 years");
    expect(formatDaysLeft(12497)).toBe("More than 10 years");
    expect(formatDaysLeft(0.4)).toBe("Less than a day");
    expect(formatDaysLeft(null)).toBe("—");
    expect(formatDaysLeft(-3)).toBe("—");
    expect(formatDaysLeftNote(12497)).toBe("At today's storage charge; transfers not included.");
    expect(formatDaysLeftNote(18)).toBe(
      "Estimate at today's storage charge for what you store now. Uploads and downloads use it faster.",
    );
  });
});
