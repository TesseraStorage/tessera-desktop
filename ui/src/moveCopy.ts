export interface MoveConflict {
  name: string;
  folder: string;
  is_folder: boolean;
}

function placeName(folder: string): string {
  const trimmed = folder.replace(/\/+$/, "");
  return trimmed || "Files";
}

export function collisionTitle(conflicts: MoveConflict[]): string {
  if (conflicts.length === 1) {
    const kind = conflicts[0].is_folder ? "folder" : "file";
    return `A ${kind} named "${conflicts[0].name}" already exists`;
  }
  return "Some of these names already exist";
}

export function collisionBody(conflicts: MoveConflict[], dest: string): string {
  const folder = placeName(conflicts[0]?.folder || dest);
  if (conflicts.length === 1) {
    return `"${conflicts[0].name}" is already in "${folder}".`;
  }
  return `Those names are already in "${folder}".`;
}

/** A transfer failure the window can show. System errors stay out. */
export function plainTransferError(error: string): string {
  const lower = error.toLowerCase();
  if (lower.includes("permission denied") || lower.includes("os error 13") || lower.includes("access is denied")) {
    return "Tessera doesn't have permission to use that file. Check the folder permission and try again.";
  }
  if (
    lower.includes("os error") ||
    lower.includes("no such file") ||
    lower.includes("cannot find the file")
  ) {
    return "That file isn't on this computer anymore.";
  }
  return error;
}
