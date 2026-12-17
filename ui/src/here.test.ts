import { describe, expect, it } from "vitest";
import { homeFromZone } from "./here";
import { arcPath, spreadDots } from "./map-geo";

describe("homeFromZone", () => {
  it("uses a bundled city for a known time zone and nothing otherwise", () => {
    expect(homeFromZone("America/New_York")).toEqual({ latitude: 40.71, longitude: -74.01 });
    expect(homeFromZone("UTC")?.latitude).toBeCloseTo(51.48);
    expect(homeFromZone("Antarctica/Troll")).toBeNull();
    expect(homeFromZone("")).toBeNull();
    expect(homeFromZone(null)).toBeNull();
  });
});

describe("spreadDots", () => {
  it("moves a host that would sit on this computer", () => {
    const [dot] = spreadDots([{ x: 100, y: 80 }], { x: 100, y: 80 });
    expect(Math.hypot(dot.x - 100, dot.y - 80)).toBeGreaterThan(15);
    expect(arcPath(100, 80, dot.x, dot.y)).not.toBeNull();
  });
});

describe("arcPath", () => {
  it("draws a curve between two points and skips a dot on top of home", () => {
    const path = arcPath(10, 20, 200, 80);
    expect(path?.startsWith("M 10.0 20.0 Q ")).toBe(true);
    expect(path?.endsWith("200.0 80.0")).toBe(true);
    expect(arcPath(10, 20, 10.4, 20.2)).toBeNull();
  });
});
