import { describe, expect, it } from "vitest";
import { reduceUsernameEdit, usernameEdit, usernameProblem, usernameSaveError } from "./username";

describe("usernameProblem", () => {
  it("asks for a name, a shorter name, or a name without a line break", () => {
    expect(usernameProblem("   ")).toBe("Enter a username.");
    expect(usernameProblem("  Ada  ")).toBeNull();
    expect(usernameProblem("a".repeat(64))).toBeNull();
    expect(usernameProblem("a".repeat(65))).toBe("Use 64 characters or fewer.");
    expect(usernameProblem("Ada\nCorp")).toBe(
      "That username can't include a line break or a hidden character.",
    );
    expect(usernameProblem("Ada\tCorp")).toBe(
      "That username can't include a line break or a hidden character.",
    );
  });
});

describe("reduceUsernameEdit", () => {
  it("opens with the current name, cancels on Escape, and ignores typing while saving", () => {
    const opened = reduceUsernameEdit(usernameEdit(), { type: "start", current: "Ada" });
    expect(opened).toEqual({ open: true, draft: "Ada", error: null, saving: false });
    expect(reduceUsernameEdit(opened, { type: "cancel" })).toEqual(usernameEdit());
    const saving = reduceUsernameEdit(opened, { type: "save" });
    expect(saving.saving).toBe(true);
    expect(reduceUsernameEdit(saving, { type: "type", value: "Other" })).toEqual(saving);
    expect(reduceUsernameEdit(saving, { type: "saved" })).toEqual(usernameEdit());
  });

  it("keeps the editor open and shows a sentence when the name is empty or the save fails", () => {
    const opened = reduceUsernameEdit(usernameEdit(), { type: "start", current: "" });
    const empty = reduceUsernameEdit(opened, { type: "save" });
    expect(empty.open).toBe(true);
    expect(empty.saving).toBe(false);
    expect(empty.error).toBe("Enter a username.");
    const failed = reduceUsernameEdit(
      { ...opened, draft: "Ada", saving: true },
      { type: "failed", message: "Sign in again to change your username." },
    );
    expect(failed.open).toBe(true);
    expect(failed.saving).toBe(false);
    expect(failed.error).toBe("Sign in again to change your username.");
  });
});

describe("usernameSaveError", () => {
  it("turns a raw status into a sentence and keeps a sentence that is already plain", () => {
    expect(usernameSaveError(new Error("unauthorized (HTTP 401)"))).toBe(
      "Sign in again to change your username.",
    );
    expect(usernameSaveError(new Error("closed (HTTP 403)"))).toBe("This account is closed.");
    expect(usernameSaveError(new Error("Enter a username."))).toBe("Enter a username.");
    expect(usernameSaveError(new Error("billing API request failed: connection refused"))).toBe(
      "Couldn't reach Tessera. Check your internet connection and try again.",
    );
  });
});
