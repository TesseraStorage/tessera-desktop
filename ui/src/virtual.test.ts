import { describe, expect, it } from "vitest";
import {
  GRID_GAP,
  GRID_MIN_TILE,
  columnCount,
  nextFocusIndex,
  virtualRange,
} from "./virtual";

describe("columnCount", () => {
  it("matches auto-fill minmax tiles and never drops below one column", () => {
    expect(columnCount(0)).toBe(1);
    expect(columnCount(GRID_MIN_TILE)).toBe(1);
    expect(columnCount(GRID_MIN_TILE * 2 + GRID_GAP)).toBe(2);
    expect(columnCount(900)).toBeGreaterThanOrEqual(4);
  });
});

describe("virtualRange", () => {
  it("mounts only the visible rows plus a small overscan", () => {
    const range = virtualRange({
      count: 5000,
      columns: 4,
      rowHeight: 180,
      gap: GRID_GAP,
      scrollTop: 1800,
      viewportHeight: 720,
      overscan: 2,
    });
    expect(range.start).toBeGreaterThan(0);
    expect(range.end).toBeLessThan(5000);
    expect(range.end - range.start).toBeLessThan(80);
    expect(range.totalHeight).toBeGreaterThan(200_000);
  });

  it("renders every item when the viewport has not been measured yet", () => {
    const range = virtualRange({
      count: 12,
      columns: 4,
      rowHeight: 180,
      gap: GRID_GAP,
      scrollTop: 0,
      viewportHeight: 0,
      overscan: 2,
    });
    expect(range.start).toBe(0);
    expect(range.end).toBe(12);
  });

  it("keeps the last rows mounted when scrollTop is past the shorter list", () => {
    const range = virtualRange({
      count: 5000,
      columns: 1,
      rowHeight: 61,
      gap: 0,
      scrollTop: 325990,
      viewportHeight: 744,
      overscan: 3,
    });
    expect(range.end).toBe(5000);
    expect(range.start).toBeLessThan(5000);
    expect(range.end - range.start).toBeGreaterThan(0);
  });
});

describe("nextFocusIndex", () => {
  it("moves through a list with up, down, home, and end", () => {
    expect(nextFocusIndex({ index: 2, count: 10, columns: 1, key: "ArrowDown", view: "list" })).toBe(3);
    expect(nextFocusIndex({ index: 2, count: 10, columns: 1, key: "ArrowUp", view: "list" })).toBe(1);
    expect(nextFocusIndex({ index: 2, count: 10, columns: 1, key: "Home", view: "list" })).toBe(0);
    expect(nextFocusIndex({ index: 2, count: 10, columns: 1, key: "End", view: "list" })).toBe(9);
    expect(nextFocusIndex({ index: 2, count: 10, columns: 1, key: "ArrowLeft", view: "list" })).toBe(2);
  });

  it("moves through a grid with arrows, home, and end", () => {
    expect(nextFocusIndex({ index: 5, count: 20, columns: 4, key: "ArrowRight", view: "grid" })).toBe(6);
    expect(nextFocusIndex({ index: 5, count: 20, columns: 4, key: "ArrowLeft", view: "grid" })).toBe(4);
    expect(nextFocusIndex({ index: 5, count: 20, columns: 4, key: "ArrowDown", view: "grid" })).toBe(9);
    expect(nextFocusIndex({ index: 5, count: 20, columns: 4, key: "ArrowUp", view: "grid" })).toBe(1);
    expect(nextFocusIndex({ index: 5, count: 20, columns: 4, key: "Home", view: "grid" })).toBe(0);
    expect(nextFocusIndex({ index: 5, count: 20, columns: 4, key: "End", view: "grid" })).toBe(19);
    expect(nextFocusIndex({ index: 0, count: 20, columns: 4, key: "ArrowLeft", view: "grid" })).toBe(0);
    expect(nextFocusIndex({ index: 19, count: 20, columns: 4, key: "ArrowDown", view: "grid" })).toBe(19);
  });
});
