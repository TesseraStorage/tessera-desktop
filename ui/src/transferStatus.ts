import { formatBytes } from "./format";

type TransferJob = {
  direction: string;
  status: string;
  bytes_done: number;
  bytes_total: number;
};

function securing(job: TransferJob): boolean {
  return (
    job.direction === "upload" &&
    (job.status === "finishing" ||
      (job.status === "running" && job.bytes_total > 0 && job.bytes_done >= job.bytes_total))
  );
}

function finished(job: TransferJob): boolean {
  return job.status === "done" || job.status === "failed" || job.status === "cancelled";
}

function percent(job: TransferJob): number {
  if (job.bytes_total <= 0) return 0;
  return Math.min(100, Math.round((job.bytes_done / job.bytes_total) * 100));
}

/** Plain status for a transfer row. */
export function transferStatus(job: TransferJob): string {
  if (job.status === "done") return "Done";
  if (securing(job)) return "Securing on the network…";
  if (job.status === "queued") return "Waiting";
  if (job.status === "paused") return "Paused";
  if (job.status === "failed") return "Failed";
  if (job.status === "cancelled") return "Cancelled";
  return job.direction === "download" ? "Downloading" : "Uploading";
}

/** Size and percent on one line, such as `80 MB of 6.8 GB · 1%`. */
export function transferProgress(job: Pick<TransferJob, "bytes_done" | "bytes_total" | "status" | "direction">): string {
  if (securing(job as TransferJob)) return `${formatBytes(job.bytes_done)} sent`;
  const pct = job.status === "done" || securing(job as TransferJob) ? 100 : percent(job as TransferJob);
  return `${formatBytes(job.bytes_done)} of ${formatBytes(job.bytes_total)} · ${pct}%`;
}

/** Short live summary for the collapsed Transfers header. */
export function transferSummary(jobs: TransferJob[]): string | null {
  const active = jobs.filter((job) => !finished(job));
  if (active.length === 0) return null;
  const done = active.reduce((sum, job) => sum + job.bytes_done, 0);
  const total = active.reduce((sum, job) => sum + job.bytes_total, 0);
  const pct = total > 0 ? Math.min(100, Math.round((done / total) * 100)) : 0;
  const uploads = active.filter((job) => job.direction === "upload").length;
  const downloads = active.filter((job) => job.direction === "download").length;
  if (uploads > 0 && downloads === 0) return `Uploading ${uploads} · ${pct}%`;
  if (downloads > 0 && uploads === 0) return `Downloading ${downloads} · ${pct}%`;
  return `${active.length} in progress · ${pct}%`;
}
