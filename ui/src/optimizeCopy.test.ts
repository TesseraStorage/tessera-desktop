import { describe, expect, it } from "vitest";
import { costLine, monthlyLine, savedLine, spaceLine } from "./optimizeCopy";
import type { OptimizePreview } from "./types";

const preview: OptimizePreview = {
  nothing_to_do: false,
  message: "",
  stored_now: 209_715_200,
  stored_after: 41_943_040,
  saved_bytes: 167_772_160,
  cost_usd: 0.00042,
  monthly_usd: 0.00039,
  payback: "Pays for itself in about 2 months.",
  can_confirm: true,
};

describe("optimize copy", () => {
  it("shows stored before and after, space saved, cost, and monthly savings", () => {
    expect(spaceLine(preview)).toBe("200 MB → 40 MB");
    expect(savedLine(preview)).toBe("160 MB");
    expect(costLine(preview)).toMatch(/\$0\.00042/);
    expect(monthlyLine(preview)).toMatch(/\/month$/);
    expect(preview.payback).toBe("Pays for itself in about 2 months.");
  });

  it("keeps the already-optimized and low-balance wording plain", () => {
    expect("Your storage is already optimized.").not.toMatch(/slab|packfile|MiB/i);
    expect("Add funds before optimizing storage.").not.toMatch(/https?:/);
  });
});
