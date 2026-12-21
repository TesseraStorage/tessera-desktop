export function formatBytes(n: number): string {
  if (!Number.isFinite(n) || n < 0) return "—";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = n;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  if (unit === 0) return `${Math.round(value)} B`;
  return `${value.toFixed(value >= 10 ? 0 : 1)} ${units[unit]}`;
}

export function formatUsd(raw: string | null | undefined): string {
  if (!raw) return "—";
  const value = Number(raw);
  if (!Number.isFinite(value)) return "—";
  return value.toLocaleString(undefined, { style: "currency", currency: "USD", minimumFractionDigits: 2, maximumFractionDigits: 4 });
}

/** Small transfer costs stay visible instead of rounding to $0.00. */
export function formatUsdCost(value: number): string {
  if (!Number.isFinite(value)) return "—";
  const digits = Math.abs(value) > 0 && Math.abs(value) < 0.01 ? 6 : 2;
  return value.toLocaleString(undefined, { style: "currency", currency: "USD", minimumFractionDigits: 2, maximumFractionDigits: digits });
}

/** Same cutoff as `tessera account`: a day count past ten 365-day years. */
const TEN_YEARS_DAYS = 10 * 365;
const YEAR_DAYS = 365;
const MONTH_DAYS = 30;

function wholeDays(days: number): number {
  return Math.floor(days);
}

function unit(count: number, one: string, many: string): string {
  return count === 1 ? `1 ${one}` : `${count} ${many}`;
}

/**
 * Time left from `days_left`. Years are 365 days and months are 30, and a
 * count past ten years uses the CLI's wording rather than a day total.
 */
export function formatDaysLeft(days: number | null | undefined): string {
  if (days == null || !Number.isFinite(days) || days < 0) return "—";
  const whole = wholeDays(days);
  if (whole > TEN_YEARS_DAYS) return "More than 10 years";
  if (whole < 1) return "Less than a day";
  let years = Math.floor(whole / YEAR_DAYS);
  const afterYears = whole % YEAR_DAYS;
  let months = Math.floor(afterYears / MONTH_DAYS);
  const left = afterYears % MONTH_DAYS;
  if (months === 12) {
    years += 1;
    months = 0;
  }
  const parts: string[] = [];
  if (years > 0) parts.push(unit(years, "year", "years"));
  if (months > 0) parts.push(unit(months, "month", "months"));
  if (left > 0) parts.push(unit(left, "day", "days"));
  return parts.join(", ");
}

/** The line under time left. Past ten years it finishes the CLI's sentence. */
export function formatDaysLeftNote(days: number | null | undefined): string {
  if (days != null && Number.isFinite(days) && days >= 0 && wholeDays(days) > TEN_YEARS_DAYS) {
    return "At today's storage charge; transfers not included.";
  }
  return "Estimate at today's storage charge for what you store now. Uploads and downloads use it faster.";
}

export function formatRelative(iso: string): string {
  if (!iso) return "";
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  const minutes = Math.round((Date.now() - date.getTime()) / 60000);
  if (minutes < 1) return "Just now";
  if (minutes < 60) return `${minutes} min ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours} hr ago`;
  const days = Math.round(hours / 24);
  if (days < 14) return `${days} days ago`;
  return formatWhen(iso);
}

/** Month and day, for a card that is too narrow for a clock time. */
export function formatDay(iso: string): string {
  if (!iso) return "";
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  return date.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

export function formatWhen(iso: string): string {
  if (!iso) return "";
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  return date.toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    year: "numeric",
    hour: "numeric",
    minute: "2-digit",
  });
}
