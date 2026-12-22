import { describe, expect, it } from "vitest";
import { balanceAboveZero, mergeAccount, showGoodStandingNote, timeLeftValue, uploadStatus } from "./Account";
import { accountStatus, plainGateBanner } from "../words";
import type { Account, Gate } from "../types";

const standing =
  "Account in good standing. Balance $99.16. As a reminder, Tessera recommends keeping at least 30 to 60 days of usage. Storage is charged continuously.";

const openGate: Gate = {
  can_upload: true,
  can_download: true,
  top_up_required: false,
  summary: "",
  uploads_line: "",
};

function account(patch: Partial<Omit<Account, "gate">> & { gate?: Partial<Gate> } = {}): Account {
  const { gate, ...rest } = patch;
  return {
    billing_id: "acct",
    status: "active",
    balance_display: "$99.16",
    standing,
    ...rest,
    gate: { ...openGate, ...gate },
  };
}

describe("showGoodStandingNote", () => {
  it("shows the note only when uploads are allowed and the balance is above zero", () => {
    expect(showGoodStandingNote(account())).toBe(true);
    expect(balanceAboveZero("$1,234.50")).toBe(true);
    expect(balanceAboveZero("$0.00")).toBe(false);
    expect(showGoodStandingNote(account({ balance_display: "$0.00" }))).toBe(false);
    expect(showGoodStandingNote(account({ gate: { can_upload: false } }))).toBe(false);
    expect(showGoodStandingNote(account({ gate: { top_up_required: true } }))).toBe(false);
    expect(showGoodStandingNote(account({ standing: "Your balance is too low." }))).toBe(false);
    expect(uploadStatus(true)).toBe("Allowed");
    expect(uploadStatus(false)).toBe("Paused, top up to continue");
    expect(timeLeftValue("$0.00", 18.2)).toBe("None");
    expect(timeLeftValue("$99.16", 18.2)).toBe("18 days");
    expect(plainGateBanner("Technical validation: upload used; your one download is still available.", false, true)).toBe(
      "Your technical validation upload is used. You can still download once. Top up to upload more.",
    );
    expect(accountStatus("active", true)).toBe("Active");
    expect(accountStatus("SUSPENDED", true)).toBe("Paused");
  });
});

describe("mergeAccount", () => {
  it("keeps a known username when a later read has none", () => {
    const previous = account({ username: "Tessera Corp" });
    const next = account({ username: "" });
    expect(mergeAccount(previous, next).username).toBe("Tessera Corp");
    expect(mergeAccount(previous, account({ username: "Newer Name" })).username).toBe("Newer Name");
    expect(mergeAccount(previous, account({ billing_id: "other", username: "" })).username).toBe("");
    expect(mergeAccount(null, next).username).toBe("");
    expect(mergeAccount(previous, account({ username: "Old Name" }), true).username).toBe("Tessera Corp");
    expect(mergeAccount(previous, account({ billing_id: "other", username: "Other" }), true).username).toBe("Other");
  });
});
