import { describe, expect, it } from "vitest";
import { itemBox, normalizeRect, pathsInMarquee, rectsIntersect } from "./marquee";

describe("marquee selection", () => {
  it("normalizes a drag in any direction", () => {
    expect(normalizeRect({ x: 40, y: 80 }, { x: 10, y: 20 })).toEqual({
      left: 10,
      top: 20,
      right: 40,
      bottom: 80,
    });
  });

  it("selects list rows that the box crosses", () => {
    const paths = ["a", "b", "c", "d"];
    const box = normalizeRect({ x: 4, y: 70 }, { x: 200, y: 140 });
    expect(
      pathsInMarquee({
        paths,
        box,
        columns: 1,
        rowHeight: 61,
        gap: 0,
        view: "list",
        gridWidth: 400,
      }),
    ).toEqual(["b", "c"]);
  });

  it("selects grid tiles that the box crosses", () => {
    const first = itemBox({ index: 0, columns: 2, rowHeight: 100, gap: 12, view: "grid", gridWidth: 412 });
    const second = itemBox({ index: 1, columns: 2, rowHeight: 100, gap: 12, view: "grid", gridWidth: 412 });
    expect(rectsIntersect(first, second)).toBe(false);
    const box = { left: 0, top: 0, right: 50, bottom: 50 };
    expect(
      pathsInMarquee({
        paths: ["one", "two", "three"],
        box,
        columns: 2,
        rowHeight: 100,
        gap: 12,
        view: "grid",
        gridWidth: 412,
      }),
    ).toEqual(["one"]);
  });
});
