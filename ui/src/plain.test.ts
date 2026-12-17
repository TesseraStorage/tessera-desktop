import { describe, expect, it } from "vitest";
import { plainNotice } from "./plain";

describe("plainNotice", () => {
  it("hides a signed auth url and says Tessera is busy", () => {
    const raw =
      "client error: http error: error sending request for url (https://index.tessera.storage/auth/check?sv=1&sc=secret&ss=sig)";
    const plain = plainNotice(raw);
    expect(plain).toBe("Tessera is busy right now. Please try again in a minute.");
    expect(plain).not.toContain("https://");
    expect(plain).not.toContain("client error");
    expect(plain).not.toContain("http error");
    expect(plain).not.toContain("sc=");
  });

  it("maps a timeout and a 502 to the busy sentence, and a refusal to the phrase", () => {
    expect(plainNotice("client error: http error: error sending request for url (https://index.tessera.storage/auth/check): operation timed out")).toBe(
      "Tessera is busy right now. Please try again in a minute.",
    );
    expect(plainNotice("client error: indexd responded with an error: HTTP 502 bad gateway")).toBe(
      "Tessera is busy right now. Please try again in a minute.",
    );
    expect(plainNotice("invalid_signature (HTTP 401)")).toBe("That recovery phrase doesn't match an account.");
    expect(plainNotice("error trying to connect: connection refused")).toBe(
      "Couldn't reach Tessera. Check your internet connection and try again.",
    );
    expect(plainNotice("a recovery phrase has 12 words")).toBe("a recovery phrase has 12 words");
    expect(
      plainNotice(
        "http error: error sending request for url (https://index.example/hosts?ts=1765401234&ss=abcforbiddenxyz)",
      ),
    ).toBe("Tessera is busy right now. Please try again in a minute.");
  });
});
