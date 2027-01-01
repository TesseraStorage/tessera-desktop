import type { BulkTick } from "./bulk";
import { visibleTransfers } from "./transfers";
import type { Account, DriveStatus, Entry, Job, Phase, PlayInfo, Settings, SyncConflict, SyncRootStatus, Version } from "./types";

type Invoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;

const e2e = import.meta.env.VITE_E2E === "1";
let showSecure = false;
let showUploads = false;
let showFolder = false;
let showLargeUpload = false;
let showMixedTransfers = false;
let freshAccount = false;
let sidebarTree = false;
let manyCount = 0;
let funded = false;
let savedSettings: Settings = { theme: "light", thumbnails: "remote", parallel: 3, details: true, keep_running: false, start_at_login: false };
type SyncScene = "list" | "add" | "syncing" | "paused" | "conflicts" | "low-balance" | "failed";
let syncScene: SyncScene = "list";
let syncFolders: SyncRootStatus[] = [
  { id: "docs", local_path: "Documents", remote_name: "Documents", mode: "two-way", paused: false, status: "Up to date", detail: "Up to date", done: 0, total: 0 },
  { id: "photos", local_path: "Photos", remote_name: "Photos", mode: "backup", paused: false, status: "Up to date", detail: "Up to date", done: 0, total: 0 },
  { id: "archive", local_path: "/Users/you/Documents/Projects/2026/Client archives/Very long folder name that should wrap cleanly on the Sync card", remote_name: "Archives", mode: "two-way", paused: false, status: "Up to date", detail: "Up to date", done: 0, total: 0 },
];
const syncConflicts: SyncConflict[] = [];
type DriveScene = "off" | "connected" | "read-only" | "macos";
let driveScene: DriveScene = "off";
type OptimizeScene = "ready" | "already" | "low" | "done";
let optimizeScene: OptimizeScene = "ready";
let storedAfterOptimize = false;
let accountFails = false;

function optimizePreview() {
  if (optimizeScene === "already" || optimizeScene === "done") {
    return {
      nothing_to_do: true,
      message: optimizeScene === "done"
        ? "Storage is optimized. Your files now use less space."
        : "Your storage is already optimized.",
      stored_now: storedAfterOptimize ? 41_943_040 : 209_715_200,
      stored_after: storedAfterOptimize ? 41_943_040 : 209_715_200,
      saved_bytes: 0,
      cost_usd: 0,
      monthly_usd: 0,
      payback: "",
      can_confirm: false,
      funds_message: null,
    };
  }
  if (optimizeScene === "low") {
    return {
      nothing_to_do: false,
      message: "",
      stored_now: 209_715_200,
      stored_after: 41_943_040,
      saved_bytes: 167_772_160,
      cost_usd: 0.00042,
      monthly_usd: 0.00039,
      payback: "Pays for itself in about 2 months.",
      can_confirm: false,
      funds_message: "Add funds before optimizing storage.",
    };
  }
  return {
    nothing_to_do: false,
    message: "",
    stored_now: 209_715_200,
    stored_after: 41_943_040,
    saved_bytes: 167_772_160,
    cost_usd: 0.00042,
    monthly_usd: 0.00039,
      payback: "Pays for itself in about 2 months.",
    can_confirm: true,
    funds_message: null,
  };
}
let driveStatus: DriveStatus = {
  phase: "Off",
  mountpoint: "Tessera",
  cache_used: 0,
  cache_limit: 2 * 1024 * 1024 * 1024,
  needs_approval: false,
  open_label: "Open in Files",
};

function readSavedSettings(): Settings {
  if (typeof sessionStorage === "undefined") return savedSettings;
  try {
    const raw = sessionStorage.getItem("tessera-e2e-settings");
    if (raw) savedSettings = { ...savedSettings, ...JSON.parse(raw) as Settings };
  } catch {
    /* keep the defaults */
  }
  return savedSettings;
}

const uploadPlaces: Record<string, { latitude: number; longitude: number; pieces: number }[]> = {
  "job-secure": [
    { latitude: 40.71, longitude: -74.01, pieces: 6 },
    { latitude: 51.51, longitude: -0.13, pieces: 3 },
    { latitude: 35.68, longitude: 139.69, pieces: 2 },
    { latitude: -33.87, longitude: 151.21, pieces: 1 },
  ],
  "up-1": [
    { latitude: 40.71, longitude: -74.01, pieces: 6 },
    { latitude: 51.51, longitude: -0.13, pieces: 3 },
  ],
  "up-2": [{ latitude: 35.68, longitude: 139.69, pieces: 2 }],
  "up-3": [
    { latitude: 48.86, longitude: 2.35, pieces: 4 },
    { latitude: 1.35, longitude: 103.82, pieces: 1 },
  ],
  "up-4": [{ latitude: -33.87, longitude: 151.21, pieces: 5 }],
  "up-5": [
    { latitude: 37.77, longitude: -122.42, pieces: 3 },
    { latitude: 52.52, longitude: 13.4, pieces: 2 },
  ],
  "up-done": [{ latitude: 41.9, longitude: 12.5, pieces: 2 }],
};

function runningUploads() {
  return ["notes.txt", "reel.mp4", "budget.pdf", "photos.zip", "draft.docx"].map((name, index) => ({
    id: `up-${index + 1}`,
    direction: "upload" as const,
    remote_path: name,
    bytes_done: (index + 1) * 1_200_000,
    bytes_total: 8_000_000,
    status: "running" as const,
  }));
}

async function tauriInvoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<T>(cmd, args);
}

const sample: Entry[] = [
  {
    name: "Project files",
    path: "Project files",
    entry_kind: "folder",
    size: 84_000_000,
    updated: "2026-12-11T12:43:00Z",
    version: 0,
    media: "other",
  },
  {
    name: "Notes",
    path: "Notes",
    entry_kind: "folder",
    size: 1280,
    updated: "2026-12-01T15:04:00Z",
    version: 0,
    media: "other",
  },
  {
    name: "harbor.mp4",
    path: "harbor.mp4",
    entry_kind: "file",
    size: 48_000_000,
    updated: "2026-12-05T18:12:00Z",
    object_id: "vid",
    version: 1,
    media: "video_native",
  },
  {
    name: "field.jpg",
    path: "field.jpg",
    entry_kind: "file",
    size: 2_400_000,
    updated: "2026-11-20T09:00:00Z",
    object_id: "img",
    version: 1,
    media: "image",
  },
];

let signedIn = false;
let words: string[] = [];
let showDone = false;
let finishStep = 0;
let username = "";
let appStore = false;
let fakeLatest = "";
let showDownload = false;
let updateFailed = false;
let refreshDelayMs = 0;
if (e2e && typeof sessionStorage !== "undefined") {
  username = sessionStorage.getItem("tessera-e2e-username") ?? "";
  appStore = sessionStorage.getItem("tessera-e2e-app-store") === "1";
  fakeLatest = sessionStorage.getItem("tessera-e2e-latest") ?? "";
  showDownload = sessionStorage.getItem("tessera-e2e-download") === "1";
  freshAccount = sessionStorage.getItem("tessera-e2e-fresh") === "1";
  sidebarTree = sessionStorage.getItem("tessera-e2e-sidebar-tree") === "1";
  showLargeUpload = sessionStorage.getItem("tessera-e2e-large-upload") === "1";
  showMixedTransfers = sessionStorage.getItem("tessera-e2e-mixed-transfers") === "1";
  updateFailed = sessionStorage.getItem("tessera-e2e-update-error") === "1";
  refreshDelayMs = Number(sessionStorage.getItem("tessera-e2e-refresh-delay") ?? "0") || 0;
}

const DEEP = ["Project files", "2024", "client-delivery", "final-masters", "reels"];

function parentOf(path: string): string {
  const slash = path.lastIndexOf("/");
  return slash === -1 ? "" : path.slice(0, slash);
}

function baseOf(path: string): string {
  const slash = path.lastIndexOf("/");
  return slash === -1 ? path : path.slice(slash + 1);
}

function sidebarCatalog(): Entry[] {
  const folders = ["xmrslaves", "xmrslaves/dietpi", "xmrslaves/full", "xmrslaves/idc", "xmrslaves/state"];
  return [
    ...folders.map((path) => ({
      name: path.split("/").pop() ?? path,
      path,
      entry_kind: "folder" as const,
      size: 0,
      updated: "2026-12-11T12:00:00Z",
      version: 0,
      media: "other" as const,
    })),
    {
      name: "harbor.mp4",
      path: "harbor.mp4",
      entry_kind: "file" as const,
      size: 48_000_000,
      updated: "2026-12-05T18:12:00Z",
      object_id: "vid",
      version: 1,
      media: "video_native" as const,
    },
  ];
}

function staticCatalog(): Entry[] {
  if (sidebarTree) return sidebarCatalog();
  const rows: Entry[] = sample.map((entry) => ({ ...entry }));
  if (typeof sessionStorage !== "undefined" && sessionStorage.getItem("tessera-e2e-collision") === "1") {
    rows.push(
      { name: "Movies", path: "Movies", entry_kind: "folder", size: 0, updated: "2026-12-11T12:00:00Z", version: 0, media: "other" },
      { name: "harbor.mp4", path: "Movies/harbor.mp4", entry_kind: "file", size: 48_000_000, updated: "2026-12-05T18:12:00Z", object_id: "movies-harbor", version: 1, media: "video_native" },
    );
  }
  let prefix = DEEP[0];
  for (let index = 1; index < DEEP.length; index += 1) {
    const name = DEEP[index];
    const path = `${prefix}/${name}`;
    rows.push({
      name,
      path,
      entry_kind: "folder",
      size: 84_000_000,
      updated: "2026-12-11T12:43:00Z",
      version: 0,
      media: "other",
    });
    prefix = path;
  }
  rows.push({
    name: "clip.mp4",
    path: `${DEEP.join("/")}/clip.mp4`,
    entry_kind: "file",
    size: 48_000_000,
    updated: "2026-12-11T12:48:00Z",
    object_id: "vid",
    version: 1,
    media: "video_native",
  });
  return rows;
}

let catalog: Entry[] | null = null;
let removed: Entry[] = [];

function library(): Entry[] {
  if (freshAccount) return [];
  if (!catalog) catalog = staticCatalog();
  return catalog;
}

function trashId(entry: Entry): string {
  return entry.object_id || `trash-${entry.path}`;
}

const mock: Invoke = async <T,>(cmd: string, args?: Record<string, unknown>): Promise<T> => {
  switch (cmd) {
    case "session_state":
      return (signedIn ? { kind: "signed_in", account_id: "acct_e2e" } : { kind: "signed_out" }) as T;
    case "begin_signup":
      words = "one two three four five six seven eight nine ten eleven twelve".split(" ");
      return { kind: "confirming", words } as T;
    case "confirm_signup":
      if (String(args?.typed ?? "").trim().split(/\s+/).length !== 12) throw new Error("mismatch");
      signedIn = true;
      return { kind: "signed_in", account_id: "acct_e2e" } as T;
    case "login":
      signedIn = true;
      return { kind: "signed_in", account_id: "acct_e2e" } as T;
    case "logout":
      signedIn = false;
      return { kind: "signed_out" } as T;
    case "update_username": {
      const name = String(args?.name ?? "").trim();
      if (!name) throw new Error("Enter a username.");
      if ([...name].length > 64) throw new Error("Use 64 characters or fewer.");
      username = name;
      return name as T;
    }
    case "account":
      if (accountFails) throw new Error("Couldn't reach Tessera. Check your internet connection and try again.");
      if (funded) {
        return {
          billing_id: "acct_e2e",
          status: "active",
          balance_display: "$99.16",
          gate: {
            can_upload: true,
            can_download: true,
            top_up_required: false,
            summary: "",
            uploads_line: "Uploads: allowed now, no top-up needed",
          },
          stored_bytes: storedAfterOptimize ? 41_943_040 : 209_715_200,
          raw_bytes: 25_165_824,
          network_bytes: storedAfterOptimize ? 125_829_120 : 629_145_600,
          storage_daily_usd: "0.0042",
          days_left: 12497,
          standing: "Account in good standing. Balance $99.16. As a reminder, Tessera recommends keeping at least 30 to 60 days of usage. Storage is charged continuously.",
          username,
          balance_usd: "99.16",
        } as T;
      }
      return {
        billing_id: "acct_e2e",
        status: "active",
        balance_display: "$0.00",
        gate: {
          can_upload: false,
          can_download: true,
          top_up_required: true,
          summary: "Technical validation: upload used; your one download is still available. Balance stays $0.00. Top up to upload again.",
          uploads_line: "Uploads are paused until you top up.",
        },
        stored_bytes: 209_715_200,
        raw_bytes: 25_165_824,
        network_bytes: 629_145_600,
        storage_daily_usd: "0.0042",
        days_left: 18.2,
        standing: "Account in good standing. Balance $0.00. As a reminder, Tessera recommends keeping at least 30 to 60 days of usage. Storage is charged continuously.",
          username,
          balance_usd: "0.00",
        } as T;
    case "browse": {
      const prefix = String(args?.prefix ?? "");
      const query = String(args?.query ?? "").trim().toLowerCase();
      const many = manyCount > 0
        ? Array.from({ length: manyCount }, (_, index) => ({
            name: `item-${index + 1}`,
            path: `item-${index + 1}`,
            entry_kind: "folder" as const,
            size: 1_000_000 * (index + 1),
            updated: "2026-12-11T12:00:00Z",
            version: 0,
            media: "other" as const,
          }))
        : null;
      if (query) {
        const rows = many ?? library();
        return rows.filter((entry) => entry.path.toLowerCase().includes(query) || entry.name.toLowerCase().includes(query)) as T;
      }
      if (many) {
        if (prefix !== "") return [] as T;
        return many as T;
      }
      return library().filter((entry) => parentOf(entry.path) === prefix) as T;
    }
    case "folder_paths": {
      if (manyCount > 0) {
        return Array.from({ length: manyCount }, (_, index) => `item-${index + 1}`) as T;
      }
      const paths = new Set<string>();
      for (const entry of library()) {
        if (entry.entry_kind !== "folder" || !entry.path) continue;
        const parts = entry.path.split("/").filter(Boolean);
        let acc = "";
        for (const part of parts) {
          acc = acc ? `${acc}/${part}` : part;
          paths.add(acc);
        }
      }
      return [...paths].sort((a, b) => a.localeCompare(b)) as T;
    }
    case "rename_path": {
      if (typeof sessionStorage !== "undefined" && sessionStorage.getItem("tessera-e2e-rename-fail") === "1") {
        throw new Error("os error 13");
      }
      const from = String(args?.from ?? "");
      const to = String(args?.to ?? "").trim();
      if (!from || !to) throw new Error("Enter a name.");
      const all = library();
      if (all.some((entry) => entry.path === to || entry.path.startsWith(`${to}/`))) {
        throw new Error("Something with that name is already in that folder.");
      }
      for (const entry of all) {
        if (entry.path === from || entry.path.startsWith(`${from}/`)) {
          entry.path = `${to}${entry.path.slice(from.length)}`;
          entry.name = baseOf(entry.path);
        }
      }
      return undefined as T;
    }
    case "create_folder": {
      const parent = String(args?.parent ?? "").replace(/\/+$/, "");
      const name = String(args?.name ?? "").trim();
      if (name) {
        library().push({
          name,
          path: parent ? `${parent}/${name}` : name,
          entry_kind: "folder",
          size: 0,
          updated: "2026-12-18T12:00:00Z",
          version: 0,
          media: "other",
        });
      }
      return undefined as T;
    }
    case "move_conflicts": {
      const paths = (args?.paths as string[] | undefined) ?? [];
      const dest = String(args?.dest ?? "").replace(/\/+$/, "");
      const all = library();
      const conflicts = paths.flatMap((from) => {
        const name = baseOf(from);
        const target = dest ? `${dest}/${name}` : name;
        if (target === from) return [];
        const hit = all.find((entry) => entry.path === target || entry.path.startsWith(`${target}/`));
        if (!hit) return [];
        const source = all.find((entry) => entry.path === from);
        return [{ name, folder: dest, is_folder: source?.entry_kind === "folder" }];
      });
      return conflicts as T;
    }
    case "move_into": {
      const paths = (args?.paths as string[] | undefined) ?? [];
      const dest = String(args?.dest ?? "").replace(/\/+$/, "");
      const mode = String(args?.mode ?? "replace");
      const all = library();
      for (const from of paths) {
        let name = baseOf(from);
        let target = dest ? `${dest}/${name}` : name;
        const taken = (path: string) => all.some((entry) => entry.path === path || entry.path.startsWith(`${path}/`));
        if (mode === "keep_both" && taken(target) && target !== from) {
          const dot = name.lastIndexOf(".");
          const stem = dot > 0 ? name.slice(0, dot) : name;
          const ext = dot > 0 ? name.slice(dot) : "";
          let n = 2;
          while (taken(dest ? `${dest}/${stem} (${n})${ext}` : `${stem} (${n})${ext}`)) n += 1;
          name = `${stem} (${n})${ext}`;
          target = dest ? `${dest}/${name}` : name;
        } else if (mode === "replace" && taken(target) && target !== from) {
          for (let index = all.length - 1; index >= 0; index -= 1) {
            const entry = all[index];
            if (entry.path === target || entry.path.startsWith(`${target}/`)) {
              removed.push(entry);
              all.splice(index, 1);
            }
          }
        }
        for (const entry of all) {
          if (entry.path === from || entry.path.startsWith(`${from}/`)) {
            entry.path = `${target}${entry.path.slice(from.length)}`;
            entry.name = baseOf(entry.path);
          }
        }
      }
      return { failed: [], done: paths.length, total: paths.length } as T;
    }
    case "trash_paths": {
      const paths = [
        ...((args?.paths as string[] | undefined) ?? []),
        ...((args?.folders as string[] | undefined) ?? []),
      ];
      const all = library();
      const gone = all.filter((entry) => paths.some((path) => entry.path === path || entry.path.startsWith(`${path}/`)));
      removed.push(...gone);
      catalog = all.filter((entry) => !gone.includes(entry));
      return { failed: [], done: paths.length, total: paths.length } as T;
    }
    case "library_total":
      return 84_000_000 as T;
    case "upload_places":
      return (uploadPlaces[String(args?.jobId ?? "")] ?? []) as T;
    case "show_secure":
      showSecure = true;
      return undefined as T;
    case "transfers":
      if (freshAccount) return [] as T;
      if (showMixedTransfers) {
        const meg = 1024 * 1024;
        return [
          {
            id: "mix-long",
            direction: "upload" as const,
            remote_path: "Project files/2024/very-long-archive-name-for-review.zip",
            bytes_done: Math.round(1.4 * meg),
            bytes_total: 80 * meg,
            status: "running" as const,
          },
          {
            id: "mix-done",
            direction: "upload" as const,
            remote_path: "notes-done.txt",
            bytes_done: 2 * meg,
            bytes_total: 2 * meg,
            status: "done" as const,
          },
          {
            id: "mix-failed",
            direction: "upload" as const,
            remote_path: "failed-copy.bin",
            bytes_done: 293 * 1024,
            bytes_total: Math.round(1.9 * meg),
            status: "failed" as const,
            error: "Didn't finish",
          },
          {
            id: "mix-paused",
            direction: "upload" as const,
            remote_path: "paused-video.mp4",
            bytes_done: 12 * meg,
            bytes_total: 48 * meg,
            status: "paused" as const,
          },
          {
            id: "mix-secure",
            direction: "upload" as const,
            remote_path: "securing-now.zip",
            bytes_done: 8 * meg,
            bytes_total: 8 * meg,
            status: "finishing" as const,
          },
          {
            id: "mix-run",
            direction: "download" as const,
            remote_path: "download-now.iso",
            bytes_done: 20 * meg,
            bytes_total: 64 * meg,
            status: "running" as const,
          },
          {
            id: "mix-wait",
            direction: "upload" as const,
            remote_path: "waiting-next.pdf",
            bytes_done: 0,
            bytes_total: 4 * meg,
            status: "queued" as const,
          },
        ] as T;
      }
      if (showLargeUpload) {
        return [{
          id: "big-1",
          direction: "upload" as const,
          remote_path: "opus-archive.zip",
          bytes_done: 80 * 1024 * 1024,
          bytes_total: Math.round(6.8 * 1024 * 1024 * 1024),
          status: "running" as const,
        }] as T;
      }
      if (showDownload) {
        return [{
          id: "down-1",
          direction: "download" as const,
          remote_path: "harbor.mp4",
          bytes_done: 24_000_000,
          bytes_total: 48_000_000,
          status: "running" as const,
        }] as T;
      }
      if (finishStep > 0) {
        const done = finishStep >= 2;
        const twoMegabytes = 2 * 1024 * 1024;
        return [{
          id: "finish-1",
          direction: "upload" as const,
          remote_path: "notes.txt",
          bytes_done: done ? twoMegabytes : 1024 * 1024,
          bytes_total: twoMegabytes,
          status: done ? "done" as const : "running" as const,
        }] as T;
      }
      if (showFolder) {
        return [
          {
            id: "vid-1",
            direction: "upload" as const,
            remote_path: "holiday/clip1.mp4",
            bytes_done: 12_000_000,
            bytes_total: 43_000_000,
            status: "running" as const,
          },
          {
            id: "vid-2",
            direction: "upload" as const,
            remote_path: "holiday/clip2.webm",
            bytes_done: 8_000_000,
            bytes_total: 43_000_000,
            status: "running" as const,
          },
          {
            id: "thumb-1",
            direction: "upload" as const,
            remote_path: ".tessera-thumbs/v1/0093e1ceb050c584a3e1.jpg",
            bytes_done: 20_000,
            bytes_total: 20_000,
            status: "running" as const,
          },
        ] as T;
      }
      if (showUploads) return runningUploads() as T;
      if (showDone) {
        return [{
          id: "up-done",
          direction: "upload" as const,
          remote_path: "report.pdf",
          bytes_done: 2_000_000,
          bytes_total: 2_000_000,
          status: "done" as const,
        }] as T;
      }
      return [
        ...(showSecure
          ? [{
              id: "job-secure",
              direction: "upload" as const,
              remote_path: "notes.txt",
              bytes_done: 10137,
              bytes_total: 10137,
              status: "finishing" as const,
            }]
          : []),
        {
          id: "job-cancelled",
          direction: "download",
          remote_path: "harbor.mp4",
          bytes_done: 1200,
          bytes_total: 48_000_000,
          status: "cancelled",
          error: "Cancelled",
        },
      ] as T;
    case "play": {
      const id = String(args?.objectId ?? "");
      if (id === "img") {
        return {
          url: "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='640' height='360'%3E%3Crect width='100%25' height='100%25' fill='%231c3a4a'/%3E%3Ccircle cx='210' cy='150' r='48' fill='%23e6d3a1'/%3E%3C/svg%3E",
          native: true,
          name: "field.jpg",
          duration_s: null,
        } as T;
      }
      return { url: "/harbor.mp4", native: true, name: "harbor.mp4", duration_s: 1 } as T;
    }
    case "sync_status": {
      if (syncScene === "syncing") {
        return syncFolders.map((row, index) =>
          index === 0
            ? { ...row, status: "Syncing", detail: "3 of 12 files", done: 3, total: 12 }
            : row,
        ) as T;
      }
      if (syncScene === "failed") {
        return syncFolders.map((row, index) =>
          index === 0
            ? {
                ...row,
                status: "Needs attention",
                detail: "Some files couldn't be synced",
                done: 0,
                total: 0,
                failures: ["notes.txt couldn't be synced", "photo.jpg couldn't be synced"],
              }
            : row,
        ) as T;
      }
      if (syncScene === "paused") {
        return syncFolders.map((row, index) =>
          index === 0 ? { ...row, paused: true, status: "Paused", detail: "Sync is paused for this folder." } : row,
        ) as T;
      }
      if (syncScene === "low-balance") {
        return syncFolders.map((row) => ({
          ...row,
          status: "Needs attention",
          detail: "Uploads paused until you top up. Downloads still work.",
        })) as T;
      }
      return syncFolders as T;
    }
    case "sync_conflicts":
      return (syncScene === "conflicts"
        ? [{ root_id: "docs", folder: "Documents", original: "notes.txt", copy: "notes (conflict this-computer 2026-12-21).txt" }]
        : syncConflicts) as T;
    case "sync_add": {
      const local = String(args?.localPath ?? "Folder");
      const remote = String(args?.remotePrefix ?? "Folder");
      const mode = String(args?.mode ?? "two-way");
      const name = local.replace(/\\/g, "/").split("/").filter(Boolean).pop() ?? local;
      const localKey = local.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
      for (const row of syncFolders) {
        const existing = row.local_path.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
        if (existing === localKey) throw new Error("That folder is already being kept in sync.");
        if (localKey.startsWith(`${existing}/`) || existing.startsWith(`${localKey}/`)) {
          throw new Error("That folder overlaps another folder that's already being kept in sync.");
        }
        if (row.remote_name.toLowerCase() === remote.trim().toLowerCase()) {
          throw new Error("A folder with that name on Tessera is already being kept in sync.");
        }
      }
      syncFolders = [
        ...syncFolders,
        { id: `folder-${syncFolders.length + 1}`, local_path: name, remote_name: remote, mode, paused: false, status: "Up to date", detail: "Up to date", done: 0, total: 0 },
      ];
      return { id: "new", local_path: local, remote_prefix: remote, mode, enabled: true, paused: false } as T;
    }
    case "sync_remove":
      syncFolders = syncFolders.filter((row) => row.id !== String(args?.id ?? ""));
      return undefined as T;
    case "sync_pause": {
      const id = String(args?.id ?? "");
      const paused = Boolean(args?.paused);
      syncFolders = syncFolders.map((row) =>
        row.id === id ? { ...row, paused, status: paused ? "Paused" : "Up to date", detail: paused ? "Sync is paused for this folder." : "Up to date" } : row,
      );
      return undefined as T;
    }
    case "sync_now": {
      const id = String(args?.id ?? "");
      const row = syncFolders.find((item) => item.id === id);
      const paused = Boolean(row?.paused) || (syncScene === "paused" && syncFolders[0]?.id === id);
      if (paused) throw new Error("Resume this folder before syncing.");
      return undefined as T;
    }
    case "sync_dismiss_conflict":
    case "sync_open_folder":
      return undefined as T;
    case "pick_sync_folder":
      return "/Users/you/Documents" as T;
    case "drive_status":
      return driveStatus as T;
    case "drive_enable":
      driveStatus = {
        ...driveStatus,
        phase: driveScene === "read-only" || !funded ? "Read-only" : "Connected",
        cache_used: 384 * 1024 * 1024,
        needs_approval: driveScene === "macos",
      };
      return driveStatus as T;
    case "drive_disable":
      driveStatus = { ...driveStatus, phase: "Off", cache_used: driveStatus.cache_used, needs_approval: false };
      return driveStatus as T;
    case "drive_set_cache_limit":
      driveStatus = { ...driveStatus, cache_limit: Number(args?.bytes ?? driveStatus.cache_limit) };
      return driveStatus as T;
    case "drive_clear_cache":
      driveStatus = { ...driveStatus, cache_used: 0 };
      return driveStatus as T;
    case "drive_open":
    case "host_os":
      return (cmd === "host_os"
        ? ((typeof sessionStorage !== "undefined" && sessionStorage.getItem("tessera-e2e-os")) || "linux")
        : undefined) as T;
    case "settings_get":
      return readSavedSettings() as T;
    case "ensure_thumbs":
      return [] as T;
    case "settings_set": {
      const next = { ...readSavedSettings(), ...(args?.settings as Settings | undefined) };
      savedSettings = next;
      try {
        sessionStorage.setItem("tessera-e2e-settings", JSON.stringify(next));
      } catch {
        /* the in-memory copy still applies for this page */
      }
      return next as T;
    }
    case "versions":
      return [] as T;
    case "trash_delete": {
      const id = String(args?.objectId ?? "");
      removed = removed.filter((entry) => trashId(entry) !== id);
      return undefined as T;
    }
    case "trash_restore": {
      const id = String(args?.objectId ?? "");
      const index = removed.findIndex((entry) => trashId(entry) === id);
      if (index >= 0) {
        const [entry] = removed.splice(index, 1);
        library().push(entry);
      }
      return undefined as T;
    }
    case "trash_list":
      return [
        {
          name: "old-notes.txt",
          path: "old-notes.txt",
          entry_kind: "file",
          size: 1200,
          updated: "2026-11-01T12:00:00Z",
          object_id: "trash1",
          version: 1,
          media: "other",
        },
        ...removed.map((entry) => ({ ...entry, object_id: trashId(entry) })),
      ] as T;
    case "optimize_preview":
      return optimizePreview() as T;
    case "optimize_run":
      if (optimizeScene === "low") throw new Error("Add funds before optimizing storage.");
      await new Promise((resolve) => setTimeout(resolve, 700));
      optimizeScene = "done";
      storedAfterOptimize = true;
      return {
        nothing_to_do: true,
        message: "Storage is optimized. Your files now use less space.",
        stored_now: 41_943_040,
        stored_after: 41_943_040,
        saved_bytes: 167_772_160,
        cost_usd: 0.00042,
        monthly_usd: 0.00039,
        payback: "Pays for itself in about 2 months.",
        can_confirm: false,
        funds_message: null,
      } as T;
    case "optimize_cancel":
      return undefined as T;
    case "open_topup":
    case "open_dashboard":
    case "open_release":
      return undefined as T;
    case "refresh":
      if (refreshDelayMs > 0) {
        await new Promise((resolve) => setTimeout(resolve, refreshDelayMs));
      }
      return undefined as T;
    case "app_info":
      return { version: "1.1.5", updates: !appStore } as T;
    case "check_update":
      if (updateFailed) throw new Error("Couldn't check for updates right now. Try again later.");
      if (appStore) return { enabled: false, current: "1.1.5", latest: "", available: false } as T;
      if (fakeLatest) {
        return { enabled: true, current: "1.1.5", latest: fakeLatest, available: fakeLatest !== "1.1.5" } as T;
      }
      return { enabled: true, current: "1.1.5", latest: "1.1.5", available: false } as T;
    default:
      return undefined as T;
  }
};

export const invoke: Invoke = (cmd, args) => (e2e ? mock(cmd, args) : tauriInvoke(cmd, args));

if (e2e && typeof window !== "undefined") {
  const hook = window as unknown as {
    __tesseraShowSecure?: () => void;
    __tesseraShowUploads?: () => void;
    __tesseraShowDone?: () => void;
    __tesseraShowFolder?: () => void;
    __tesseraShowLargeUpload?: () => void;
    __tesseraShowMixedTransfers?: () => void;
    __tesseraFresh?: () => void;
    __tesseraMany?: (count: number) => void;
    __tesseraFunded?: () => void;
    __tesseraOptimizeScene?: (scene: OptimizeScene) => void;
    __tesseraArmFinish?: () => void;
    __tesseraMarkFinished?: () => void;
    __tesseraResetFinish?: () => void;
    __tesseraUsername?: (name: string) => void;
    __tesseraAppStore?: (on: boolean) => void;
    __tesseraFakeRelease?: (latest: string) => void;
    __tesseraShowDownload?: () => void;
    __tesseraSyncScene?: (scene: SyncScene) => void;
    __tesseraDriveScene?: (scene: DriveScene) => void;
    __tesseraAccountFails?: (on: boolean) => void;
    __tesseraRefreshDelay?: (ms: number) => void;
  };
  hook.__tesseraRefreshDelay = (ms: number) => {
    refreshDelayMs = ms;
  };
  hook.__tesseraSyncScene = (scene: SyncScene) => {
    syncScene = scene;
    if (scene === "low-balance") funded = false;
  };
  hook.__tesseraDriveScene = (scene: DriveScene) => {
    driveScene = scene;
    if (scene === "off") {
      driveStatus = { ...driveStatus, phase: "Off", cache_used: 0, needs_approval: false };
    } else if (scene === "connected") {
      funded = true;
      driveStatus = {
        ...driveStatus,
        phase: "Connected",
        cache_used: 384 * 1024 * 1024,
        needs_approval: false,
        open_label: "Open in Files",
      };
    } else if (scene === "read-only") {
      funded = false;
      driveStatus = {
        ...driveStatus,
        phase: "Read-only",
        cache_used: 384 * 1024 * 1024,
        needs_approval: false,
      };
    } else {
      driveStatus = {
        ...driveStatus,
        phase: "Approval needed",
        cache_used: 128 * 1024 * 1024,
        needs_approval: true,
        open_label: "Open in Finder",
      };
    }
  };
  hook.__tesseraUsername = (name: string) => {
    username = name;
  };
  hook.__tesseraAppStore = (on: boolean) => {
    appStore = on;
  };
  hook.__tesseraFakeRelease = (latest: string) => {
    fakeLatest = latest;
  };
  hook.__tesseraShowDownload = () => {
    showDownload = true;
  };
  hook.__tesseraArmFinish = () => {
    finishStep = 1;
  };
  hook.__tesseraMarkFinished = () => {
    finishStep = 2;
  };
  hook.__tesseraResetFinish = () => {
    finishStep = 0;
  };
  hook.__tesseraShowSecure = () => {
    showSecure = true;
  };
  hook.__tesseraShowUploads = () => {
    showUploads = true;
  };
  hook.__tesseraShowDone = () => {
    showDone = true;
  };
  hook.__tesseraShowFolder = () => {
    showFolder = true;
  };
  hook.__tesseraShowLargeUpload = () => {
    showLargeUpload = true;
  };
  hook.__tesseraShowMixedTransfers = () => {
    showMixedTransfers = true;
  };
  hook.__tesseraFresh = () => {
    freshAccount = true;
    catalog = [];
  };
  hook.__tesseraMany = (count: number) => {
    manyCount = count;
  };
  hook.__tesseraFunded = (on?: boolean) => {
    funded = on !== false;
  };
  hook.__tesseraAccountFails = (on: boolean) => {
    accountFails = on;
  };
  hook.__tesseraOptimizeScene = (scene: OptimizeScene) => {
    optimizeScene = scene;
    storedAfterOptimize = scene === "done";
    if (scene === "low") funded = false;
    else funded = true;
  };
}

export async function listenBulk(event: string, onTick: (tick: BulkTick) => void): Promise<() => void> {
  if (e2e) return () => undefined;
  try {
    const { listen } = await import("@tauri-apps/api/event");
    const stop = await listen<BulkTick>(event, (message) => onTick(message.payload));
    return () => {
      stop();
    };
  } catch {
    return () => undefined;
  }
}

export async function sessionState(): Promise<Phase> {
  return invoke("session_state");
}

export async function account(): Promise<Account> {
  return invoke("account");
}

export async function browse(prefix: string, query: string, sort: string): Promise<Entry[]> {
  return invoke("browse", { prefix, query, sort });
}

export async function transfers(): Promise<Job[]> {
  return visibleTransfers(await invoke<Job[]>("transfers"));
}

export async function play(objectId: string): Promise<PlayInfo> {
  return invoke("play", { objectId });
}

export async function loadSettings(): Promise<Settings> {
  return invoke("settings_get");
}

export async function saveSettings(settings: Settings): Promise<Settings> {
  return invoke("settings_set", { settings });
}

export async function versions(path: string): Promise<Version[]> {
  return invoke("versions", { path });
}
