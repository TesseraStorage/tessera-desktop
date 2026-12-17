import { describe, expect, it } from "vitest";
import { shortPlace } from "./place";

describe("shortPlace", () => {
  it("keeps the last two folders and drops the rest of the path", () => {
    expect(shortPlace("/home/tessera/Downloads/Tessera")).toBe("Downloads/Tessera");
    expect(shortPlace("C:\\Users\\tessera\\Downloads\\Tessera")).toBe("Downloads/Tessera");
    expect(shortPlace("/tmp/inbox")).toBe("tmp/inbox");
    expect(shortPlace("/tmp")).toBe("tmp");
    expect(shortPlace("")).toBe("");
  });
});
