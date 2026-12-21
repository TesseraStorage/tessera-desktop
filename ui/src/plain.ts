const BUSY = "Tessera is busy right now. Please try again in a minute.";
const UNREACHABLE = "Couldn't reach Tessera. Check your internet connection and try again.";
const REJECTED = "That recovery phrase doesn't match an account.";
const GENERIC = "Something went wrong. Try again.";

function stripUrls(text: string): string {
  return text.replace(/https?:\/\/[^)\s]+/g, "[redacted]");
}

function hasStatus(text: string, code: string): boolean {
  const pattern = new RegExp(`(^|\\D)${code}(\\D|$)`);
  return pattern.test(text);
}

/** Status from `(HTTP 401)`. A timestamp or a signature is not a status. */
function typedStatus(text: string): number | undefined {
  const match = text.match(/\(http (\d{3})\)/);
  return match ? Number(match[1]) : undefined;
}

function looksTechnical(text: string): boolean {
  const lower = text.toLowerCase();
  if (
    lower.includes("database:") ||
    lower.includes("io:") ||
    lower.includes("os error") ||
    lower.includes("errno") ||
    lower.includes("sqlite") ||
    lower.includes("reqwest") ||
    lower.includes("serde") ||
    lower.includes("fusermount") ||
    lower.includes("cfapi") ||
    lower.includes("hresult") ||
    lower.includes("::") ||
    /[a-z]+_[a-z0-9_]+/.test(text) ||
    /(?:^|[\s(])(?:\/|[A-Za-z]:\\)/.test(text)
  ) {
    return true;
  }
  const trimmed = text.trim();
  return (
    trimmed.length > 0 &&
    /^[a-z]/.test(trimmed) &&
    !/[.!?]$/.test(trimmed)
  );
}

/** Last-resort mapper so a raw client failure never stays on screen. */
export function plainNotice(text: string): string {
  const stripped = stripUrls(text);
  const lower = stripped.toLowerCase();
  if (lower.includes("does not match this account")) return REJECTED;
  const offline =
    lower.includes("connection refused") ||
    lower.includes("failed to connect") ||
    lower.includes("error trying to connect") ||
    lower.includes("dns");
  const technical =
    offline ||
    looksTechnical(stripped) ||
    lower.includes("client error") ||
    lower.includes("http error") ||
    lower.includes("error sending request") ||
    lower.includes("billing api") ||
    lower.includes("indexd") ||
    lower.includes("(http") ||
    lower.includes("operation timed out") ||
    typedStatus(lower) !== undefined ||
    hasStatus(lower, "502") ||
    hasStatus(lower, "503") ||
    hasStatus(lower, "504");
  if (!technical) return text;
  const busy =
    lower.includes("timed out") ||
    lower.includes("timeout") ||
    lower.includes("bad gateway") ||
    lower.includes("reset") ||
    hasStatus(lower, "502") ||
    hasStatus(lower, "503") ||
    hasStatus(lower, "504");
  const status = typedStatus(lower);
  if (!busy && (status === 401 || status === 403)) {
    return REJECTED;
  }
  if (busy || lower.includes("error sending request") || lower.includes("http error") || lower.includes("indexd")) {
    return BUSY;
  }
  if (lower.includes("connection refused") || lower.includes("dns") || lower.includes("failed to connect")) {
    return UNREACHABLE;
  }
  if (lower.includes("database:") || lower.includes("sqlite") || lower.includes("io:")) {
    return "Tessera couldn't read its saved file list. Try again.";
  }
  return GENERIC;
}

export function shown(err: unknown): string {
  const text = err instanceof Error ? err.message : String(err);
  return plainNotice(text);
}

export function plainTransferError(text: string | undefined): string {
  if (!text) return "A transfer failed. Try again.";
  return plainNotice(text);
}
