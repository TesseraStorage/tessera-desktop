import { describe, expect, it } from "vitest";
import { explainIndent } from "./Explain";

describe("explainIndent", () => {
  it("lines the note up with the icon and never starts left of the list", () => {
    expect(explainIndent(320, 240)).toBe(80);
    expect(explainIndent(240, 240)).toBe(0);
    expect(explainIndent(200, 240)).toBe(0);
  });
});
