import { describe, expect, it } from "vitest";
import { clampMenuPlace } from "./menuPlace";

describe("clampMenuPlace", () => {
  it("keeps a menu that already fits", () => {
    expect(clampMenuPlace(40, 50, 180, 120, 800, 600)).toEqual({ left: 40, top: 50 });
  });

  it("pulls a menu back from the right and bottom edges", () => {
    expect(clampMenuPlace(760, 560, 180, 120, 800, 600)).toEqual({ left: 612, top: 472 });
  });

  it("does not push a menu past the top or left margin", () => {
    expect(clampMenuPlace(-20, -10, 180, 120, 800, 600)).toEqual({ left: 8, top: 8 });
  });
});
