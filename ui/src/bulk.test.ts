import { describe, expect, it } from "vitest";
import {
  activityLabel,
  emptyTrashConfirm,
  emptyTrashResult,
  emptyingTrash,
  mergeBack,
  moveResult,
  plainNotice,
  trashResult,
  withoutIds,
  withoutPaths,
} from "./bulk";

const rows = [
  { path: "a.txt", object_id: "1" },
  { path: "b.txt", object_id: "2" },
  { path: "Notes", object_id: "3" },
];

describe("bulk file actions", () => {
  it("asks before emptying trash and reports progress in plain language", () => {
    expect(emptyTrashConfirm(4)).toBe("Permanently delete 4 items in the trash? This can't be undone.");
    expect(emptyTrashConfirm(1)).toBe("Permanently delete 1 item in the trash? This can't be undone.");
    expect(emptyingTrash(2, 4)).toBe("Emptying trash… 2 of 4");
    expect(emptyTrashResult(0, 4)).toBe("Trash emptied.");
    expect(emptyTrashResult(1, 4)).toBe("1 item could not be deleted. It is still in Trash.");
    expect(emptyTrashResult(4, 4)).toBe("Couldn't delete those items. They are still in Trash.");
  });

  it("hides a selection immediately and puts only the failures back", () => {
    expect(withoutPaths(rows, ["a.txt", "Notes"]).map((row) => row.path)).toEqual(["b.txt"]);
    const hidden = rows.filter((row) => row.path !== "b.txt");
    expect(mergeBack([{ path: "b.txt", object_id: "2" }], hidden, ["Notes"]).map((row) => row.path)).toEqual([
      "b.txt",
      "Notes",
    ]);
    expect(withoutIds(rows, ["1"]).map((row) => row.object_id)).toEqual(["2", "3"]);
  });

  it("describes trash and move results without internal wording", () => {
    expect(activityLabel("Moving to Trash", 1, 3)).toBe("Moving to Trash… 1 of 3");
    expect(trashResult(0, 3)).toBe("Moved 3 items to Trash.");
    expect(trashResult(1, 3)).toBe("1 item could not be moved to Trash. It is still here.");
    expect(trashResult(1, 1)).toBe("Couldn't move that item to Trash. It is still here.");
    expect(moveResult(0, 2)).toBe("Moved 2 items.");
    expect(moveResult(2, 2)).toBe("Couldn't move those items. They are still here.");
    expect(plainNotice("not found: notes.txt", "Couldn't move those items. Try again.")).toBe(
      "Couldn't move those items. Try again.",
    );
    expect(plainNotice("A folder cannot be moved into itself.", "Couldn't move those items. Try again.")).toBe(
      "A folder cannot be moved into itself.",
    );
  });
});
