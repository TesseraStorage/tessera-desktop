import { describe, expect, it } from "vitest";
import { collisionBody, collisionTitle, plainTransferError } from "./moveCopy";

describe("move collision copy", () => {
  it("names the file and the folder, and hides a system error", () => {
    const one = [{ name: "Z", folder: "Movies", is_folder: false }];
    expect(collisionTitle(one)).toBe('A file named "Z" already exists');
    expect(collisionBody(one, "Movies")).toBe('"Z" is already in "Movies".');
    expect(collisionTitle([{ name: "Movies", folder: "", is_folder: true }])).toBe(
      'A folder named "Movies" already exists',
    );
    expect(collisionBody([{ name: "Z", folder: "", is_folder: false }], "")).toBe(
      '"Z" is already in "Files".',
    );
    expect(plainTransferError("No such file or directory (os error 2)")).toBe(
      "That file isn't on this computer anymore.",
    );
    expect(plainTransferError("No such file or directory (os error 2)")).not.toContain("os error");
  });
});
