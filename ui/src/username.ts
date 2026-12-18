import { shown } from "./plain";

export interface UsernameEdit {
  open: boolean;
  draft: string;
  error: string | null;
  saving: boolean;
}

export function usernameEdit(): UsernameEdit {
  return { open: false, draft: "", error: null, saving: false };
}

export type UsernameAction =
  | { type: "start"; current: string }
  | { type: "cancel" }
  | { type: "type"; value: string }
  | { type: "save" }
  | { type: "saved" }
  | { type: "failed"; message: string };

function badCharacter(value: string): boolean {
  for (const char of value) {
    const code = char.codePointAt(0) ?? 0;
    if (code === 0x2028 || code === 0x2029 || /\p{Cc}/u.test(char)) return true;
  }
  return false;
}

/** Why a draft cannot be saved, in a sentence, or null when it can. */
export function usernameProblem(raw: string): string | null {
  const name = raw.trim();
  if (!name) return "Enter a username.";
  if ([...name].length > 64) return "Use 64 characters or fewer.";
  if (badCharacter(name)) return "That username can't include a line break or a hidden character.";
  return null;
}

/** A sentence for a failed save. A raw status never reaches the screen. */
export function usernameSaveError(err: unknown): string {
  const text = err instanceof Error ? err.message : String(err);
  const status = text.toLowerCase().match(/\(http (\d{3})\)/)?.[1];
  if (status === "401") return "Sign in again to change your username.";
  if (status === "403") return "This account is closed.";
  const sentence = shown(err);
  if (sentence === "That recovery phrase doesn't match an account.") {
    return "Couldn't save that username. Try again.";
  }
  return sentence;
}

export function reduceUsernameEdit(state: UsernameEdit, action: UsernameAction): UsernameEdit {
  switch (action.type) {
    case "start":
      return { open: true, draft: action.current, error: null, saving: false };
    case "cancel":
      return usernameEdit();
    case "type":
      if (!state.open || state.saving) return state;
      return { ...state, draft: action.value, error: null };
    case "save": {
      if (!state.open || state.saving) return state;
      const problem = usernameProblem(state.draft);
      if (problem) return { ...state, error: problem, saving: false };
      return { ...state, error: null, saving: true };
    }
    case "saved":
      return usernameEdit();
    case "failed":
      return { ...state, saving: false, error: action.message };
    default:
      return state;
  }
}
