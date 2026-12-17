/** Plain status for a transfer row. A download that is moving says Downloading. */
export function transferStatus(job: { direction: string; status: string; bytes_done: number; bytes_total: number }): string {
  if (job.direction === "download") {
    if (job.status === "done") return "Downloaded";
    if (job.status === "queued") return "Waiting";
    if (job.status === "paused") return "Paused";
    if (job.status === "failed") return "Didn't finish";
    if (job.status === "cancelled") return "Cancelled";
    return "Downloading";
  }
  if (job.status === "done") return "Upload · Done";
  const securing =
    job.status === "finishing" ||
    (job.status === "running" && job.bytes_total > 0 && job.bytes_done >= job.bytes_total);
  if (securing) return "Securing on the network…";
  if (job.status === "queued") return "Upload · Waiting";
  if (job.status === "paused") return "Upload · Paused";
  if (job.status === "failed") return "Upload · Didn't finish";
  if (job.status === "cancelled") return "Upload · Cancelled";
  return "Upload · Sending";
}
