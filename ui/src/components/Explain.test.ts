import { describe, expect, it } from "vitest";
import { placeTip } from "./Explain";

describe("placeTip", () => {
  it("sits under the icon and stays inside the window", () => {
    expect(placeTip({ left: 40, top: 80, bottom: 100 }, { width: 800, height: 600 })).toEqual({
      top: 108,
      left: 40,
      width: 320,
    });
    expect(placeTip({ left: 700, top: 80, bottom: 100 }, { width: 800, height: 600 }).left).toBe(468);
  });

  it("flips above the icon when the bottom of the window is close", () => {
    const placed = placeTip({ left: 40, top: 540, bottom: 560 }, { width: 800, height: 600 });
    expect(placed.top).toBeLessThan(540);
  });

  it("stops above the next section instead of covering its heading", () => {
    const placed = placeTip({ left: 40, top: 200, bottom: 220 }, { width: 800, height: 600 }, 320, 72, 250);
    expect(placed.top + 72).toBe(250);
    const clear = placeTip({ left: 40, top: 200, bottom: 220 }, { width: 800, height: 600 }, 320, 72, 400);
    expect(clear.top).toBe(228);
  });
});
