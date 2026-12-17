import { describe, expect, it } from "vitest";
import { planCrumbs, type Crumb } from "./crumbs";

function crumbs(n: number): Crumb[] {
  return Array.from({ length: n }, (_, i) => ({ label: `p${i}`, path: `p${i}` }));
}

describe("planCrumbs", () => {
  it("keeps a short path intact", () => {
    const plan = planCrumbs(crumbs(3), false);
    expect(plan.hidden).toEqual([]);
    expect(plan.visible).toHaveLength(3);
  });

  it("hides the middle of a deep path and keeps the ends", () => {
    const plan = planCrumbs(crumbs(6), false);
    expect(plan.visible.map((crumb) => crumb.label)).toEqual(["p0", "p4", "p5"]);
    expect(plan.hidden.map((crumb) => crumb.label)).toEqual(["p1", "p2", "p3"]);
  });

  it("keeps only the current folder when the bar is narrow", () => {
    const plan = planCrumbs(crumbs(5), true);
    expect(plan.visible.map((crumb) => crumb.label)).toEqual(["p0", "p4"]);
    expect(plan.hidden).toHaveLength(3);
  });
});
