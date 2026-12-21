import { formatBytes } from "./format";
import { formatUsdCost } from "./format";
import type { OptimizePreview } from "./types";

export function spaceLine(preview: OptimizePreview): string {
  return `${formatBytes(preview.stored_now)} → ${formatBytes(preview.stored_after)}`;
}

export function savedLine(preview: OptimizePreview): string {
  return formatBytes(preview.saved_bytes);
}

export function costLine(preview: OptimizePreview): string {
  return formatUsdCost(preview.cost_usd);
}

export function monthlyLine(preview: OptimizePreview): string {
  return `${formatUsdCost(preview.monthly_usd)}/month`;
}
