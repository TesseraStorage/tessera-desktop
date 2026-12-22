/** One sentence for a blocked upload, used in the sidebar, the account page, and tooltips. */
export const UPLOADS_PAUSED = "Uploads paused, top up to continue";

/** Plain warning for the file list. The server sentence stays off the screen. */
export function plainGateBanner(summary: string, canUpload: boolean, canDownload: boolean): string | null {
  if (canUpload && canDownload) return null;
  const text = summary.toLowerCase();
  const validation = text.includes("technical validation") || text.includes("upload used") || text.includes("free trial");
  if (validation && !canUpload && canDownload) {
    return "Your technical validation upload is used. You can still download once. Top up to upload more.";
  }
  if (validation && !canUpload && !canDownload) {
    return "Your technical validation upload and download are used. Top up to continue.";
  }
  if (!canUpload && !canDownload) return "Uploads and downloads are paused. Top up to continue.";
  if (!canUpload) return UPLOADS_PAUSED;
  return "Downloads are paused. Top up to continue.";
}

export function accountStatus(status: string, canUpload: boolean): string {
  if (!canUpload) return "Uploads paused";
  const trimmed = status.trim().toLowerCase();
  if (!trimmed) return "—";
  if (trimmed === "active" || trimmed === "ok" || trimmed === "good") return "Active";
  if (trimmed === "suspended" || trimmed === "disabled") return "Paused";
  if (trimmed === "pending") return "Waiting";
  if (trimmed.includes(" ") || trimmed.includes("_")) return "See the note above";
  return trimmed.charAt(0).toUpperCase() + trimmed.slice(1);
}
