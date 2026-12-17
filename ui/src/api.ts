import type { BulkTick } from "./bulk";
import { visibleTransfers } from "./transfers";
import type { Account, Entry, Job, Phase, PlayInfo, Settings, Version } from "./types";

type Invoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;

const e2e = import.meta.env.VITE_E2E === "1";
let showSecure = false;
let showUploads = false;
let showFolder = false;
let manyCount = 0;
let funded = false;
let savedSettings: Settings = { theme: "light", thumbnails: "remote", parallel: 3, details: true };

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
if (e2e && typeof sessionStorage !== "undefined") {
  username = sessionStorage.getItem("tessera-e2e-username") ?? "";
  appStore = sessionStorage.getItem("tessera-e2e-app-store") === "1";
  fakeLatest = sessionStorage.getItem("tessera-e2e-latest") ?? "";
  showDownload = sessionStorage.getItem("tessera-e2e-download") === "1";
  updateFailed = sessionStorage.getItem("tessera-e2e-update-error") === "1";
}

const DEEP = ["Project files", "2024", "client-delivery", "final-masters", "reels"];

function deepEntries(prefix: string): Entry[] {
  const parts = prefix.split("/");
  const index = DEEP.indexOf(parts[parts.length - 1] ?? "");
  if (index >= 0 && index < DEEP.length - 1 && parts.length === index + 1) {
    const name = DEEP[index + 1];
    const path = `${prefix}/${name}`;
    return [{
      name,
      path,
      entry_kind: "folder",
      size: 84_000_000,
      updated: "2026-12-11T12:43:00Z",
      version: 0,
      media: "other",
    }];
  }
  if (prefix === DEEP.join("/")) {
    return [{
      name: "clip.mp4",
      path: `${prefix}/clip.mp4`,
      entry_kind: "file",
      size: 48_000_000,
      updated: "2026-12-11T12:48:00Z",
      object_id: "vid",
      version: 1,
      media: "video_native",
    }];
  }
  return [];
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
    case "account":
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
          stored_bytes: 125_829_120,
          raw_bytes: 84_000_000,
          network_bytes: 377_487_360,
          storage_daily_usd: "0.0042",
          days_left: 12497,
          standing: "Account in good standing. Balance $99.16. As a reminder, Tessera recommends keeping at least 30 to 60 days of usage. Storage is charged continuously.",
          username,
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
          uploads_line: "Uploads: blocked until you top up.",
        },
        stored_bytes: 125_829_120,
        raw_bytes: 84_000_000,
        network_bytes: 377_487_360,
        storage_daily_usd: "0.0042",
        days_left: 18.2,
        standing: "Account in good standing. Balance $0.00. As a reminder, Tessera recommends keeping at least 30 to 60 days of usage. Storage is charged continuously.",
        username,
      } as T;
    case "browse": {
      const prefix = String(args?.prefix ?? "");
      if (manyCount > 0) {
        if (prefix !== "") return [] as T;
        return Array.from({ length: manyCount }, (_, index) => ({
          name: `item-${index + 1}`,
          path: `item-${index + 1}`,
          entry_kind: "folder" as const,
          size: 1_000_000 * (index + 1),
          updated: "2026-12-11T12:00:00Z",
          version: 0,
          media: "other" as const,
        })) as T;
      }
      if (prefix.startsWith("Project files")) return deepEntries(prefix) as T;
      return sample as T;
    }
    case "library_total":
      return 84_000_000 as T;
    case "upload_places":
      return (uploadPlaces[String(args?.jobId ?? "")] ?? []) as T;
    case "show_secure":
      showSecure = true;
      return undefined as T;
    case "transfers":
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
    case "trash_delete":
      return undefined as T;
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
      ] as T;
    case "open_topup":
    case "open_dashboard":
    case "open_release":
      return undefined as T;
    case "app_info":
      return { version: "1.0.0", updates: !appStore } as T;
    case "check_update":
      if (updateFailed) throw new Error("Couldn't check for updates right now. Try again later.");
      if (appStore) return { enabled: false, current: "1.0.0", latest: "", available: false } as T;
      if (fakeLatest) {
        return { enabled: true, current: "1.0.0", latest: fakeLatest, available: fakeLatest !== "1.0.0" } as T;
      }
      return { enabled: true, current: "1.0.0", latest: "1.0.0", available: false } as T;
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
    __tesseraMany?: (count: number) => void;
    __tesseraFunded?: () => void;
    __tesseraArmFinish?: () => void;
    __tesseraMarkFinished?: () => void;
    __tesseraResetFinish?: () => void;
    __tesseraUsername?: (name: string) => void;
    __tesseraAppStore?: (on: boolean) => void;
    __tesseraFakeRelease?: (latest: string) => void;
    __tesseraShowDownload?: () => void;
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
  hook.__tesseraMany = (count: number) => {
    manyCount = count;
  };
  hook.__tesseraFunded = (on?: boolean) => {
    funded = on !== false;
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
