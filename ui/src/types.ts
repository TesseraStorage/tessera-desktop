export type Phase =
  | { kind: "signed_out"; notice?: string }
  | { kind: "confirming"; words: string[] }
  | { kind: "signed_in"; account_id: string; notice?: string };

export interface Gate {
  can_upload: boolean;
  can_download: boolean;
  top_up_required: boolean;
  summary: string;
  uploads_line: string;
}

export interface Account {
  billing_id: string;
  status: string;
  balance_display: string;
  gate: Gate;
  stored_bytes?: number | null;
  raw_bytes?: number | null;
  network_bytes?: number | null;
  storage_daily_usd?: string;
  days_left?: number | null;
  standing?: string | null;
  /** Name chosen at signup. Empty when none was picked. */
  username?: string;
  balance_usd?: string;
}

export interface OptimizePreview {
  nothing_to_do: boolean;
  message: string;
  stored_now: number;
  stored_after: number;
  saved_bytes: number;
  cost_usd: number;
  monthly_usd: number;
  payback: string;
  can_confirm: boolean;
  funds_message?: string | null;
}

export interface Place {
  latitude: number;
  longitude: number;
  pieces: number;
}

export interface Entry {
  name: string;
  path: string;
  entry_kind: "file" | "folder";
  size: number;
  updated: string;
  object_id?: string;
  sha256?: string;
  version: number;
  local_path?: string;
  media: "image" | "video_native" | "video_remux" | "other";
}

export interface Job {
  id: string;
  direction: "upload" | "download";
  remote_path: string;
  bytes_done: number;
  bytes_total: number;
  status: "queued" | "running" | "paused" | "failed" | "done" | "cancelled" | "finishing";
  error?: string;
}

export interface Version {
  object_id: string;
  logical_path: string;
  sha256: string;
  size: number;
  remote_updated: string;
  version: number;
}

export interface Settings {
  theme: "system" | "light" | "dark";
  thumbnails: "remote" | "local";
  parallel: number;
  /** Absent means the details panel is shown, so older saved settings keep opening it. */
  details?: boolean;
  keep_running?: boolean;
  start_at_login?: boolean;
}

export interface SyncRootStatus {
  id: string;
  local_path: string;
  remote_name: string;
  mode: string;
  paused: boolean;
  status: string;
  detail: string;
  done: number;
  total: number;
  failures?: string[];
}

export interface SyncConflict {
  root_id: string;
  folder: string;
  original: string;
  copy: string;
}

export interface DriveStatus {
  phase: string;
  mountpoint: string;
  cache_used: number;
  cache_limit: number;
  needs_approval: boolean;
  open_label: string;
}

export interface PlayInfo {
  url: string;
  native: boolean;
  name: string;
  duration_s?: number | null;
}
