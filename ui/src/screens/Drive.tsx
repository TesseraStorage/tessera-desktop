import { useCallback, useEffect, useRef, useState } from "react";
import { HardDrive, Loader2 } from "lucide-react";
import { invoke } from "../api";
import { Choice } from "../components/Choice";
import { formatBytes } from "../format";
import { shown } from "../plain";
import type { Account, DriveStatus } from "../types";

const LIMITS = [
  { value: String(512 * 1024 * 1024), label: "512 MB" },
  { value: String(2 * 1024 * 1024 * 1024), label: "2 GB" },
  { value: String(8 * 1024 * 1024 * 1024), label: "8 GB" },
];

function pillClass(phase: string): string {
  if (phase === "Connected") return "drive-pill on";
  if (phase === "Read-only" || phase === "Approval needed") return "drive-pill warn";
  if (phase === "Connecting" || phase === "Paused") return "drive-pill wait";
  return "drive-pill";
}

function fileManagerName(openLabel?: string): string {
  if (openLabel?.includes("Finder")) return "Finder";
  if (openLabel?.includes("Explorer")) return "File Explorer";
  if (openLabel?.includes("Files")) return "Files";
  return "your file manager";
}

export function DriveScreen({
  account,
  onNotice,
}: {
  account: Account | null;
  onNotice: (text: string) => void;
}) {
  const [status, setStatus] = useState<DriveStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [clearing, setClearing] = useState(false);
  const [ready, setReady] = useState(false);
  const lastPollError = useRef("");
  const lowBalance = Boolean(account && !account.gate.can_upload);
  const enabled = Boolean(status && status.phase !== "Off");
  const needsApproval = Boolean(status?.needs_approval);

  const refresh = useCallback(async () => {
    try {
      setStatus(await invoke<DriveStatus>("drive_status"));
    } catch (err) {
      const text = shown(err);
      if (lastPollError.current !== text) {
        lastPollError.current = text;
        onNotice(text);
      }
    } finally {
      setReady(true);
    }
  }, [onNotice]);

  useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => void refresh(), 2000);
    return () => window.clearInterval(timer);
  }, [refresh]);

  async function toggle() {
    if (!status) return;
    setBusy(true);
    try {
      const next = enabled
        ? await invoke<DriveStatus>("drive_disable")
        : await invoke<DriveStatus>("drive_enable");
      setStatus(next);
    } catch (err) {
      onNotice(shown(err));
    } finally {
      setBusy(false);
    }
  }

  async function setLimit(bytes: number) {
    try {
      setStatus(await invoke<DriveStatus>("drive_set_cache_limit", { bytes }));
    } catch (err) {
      onNotice(shown(err));
    }
  }

  async function clearCache() {
    setClearing(true);
    try {
      setStatus(await invoke<DriveStatus>("drive_clear_cache"));
      onNotice("Downloaded copies removed.");
    } catch (err) {
      onNotice(shown(err));
    } finally {
      setClearing(false);
    }
  }

  const used = status?.cache_used ?? 0;
  const limit = status?.cache_limit ?? 2 * 1024 * 1024 * 1024;
  const pct = limit > 0 ? Math.min(100, Math.round((used / limit) * 100)) : 0;
  const phase = needsApproval && enabled
    ? "Approval needed"
    : lowBalance && enabled
      ? "Read-only"
      : (status?.phase ?? "Off");
  const manager = fileManagerName(status?.open_label);

  if (!ready) {
    return (
      <div className="content drive-screen">
        <h1>Drive</h1>
        <p className="lede" role="status">Loading Drive…</p>
      </div>
    );
  }

  return (
    <div className="content drive-screen">
      <div className="sync-head">
        <div>
          <h1>Drive</h1>
          <p className="lede">Open your Tessera files in this computer’s file manager. Files download when you open them.</p>
        </div>
        <span className={pillClass(phase)}>{phase}</span>
      </div>
      {enabled && (lowBalance || phase.startsWith("Read-only")) && (
        <div className="banner" role="status">
          <p>You can still open files. Saving changes waits until you add funds.</p>
          <button className="btn" type="button" onClick={() => void invoke("open_dashboard").catch((err) => onNotice(shown(err)))}>
            Top up
          </button>
        </div>
      )}
      {status?.needs_approval && (
        <div className="banner" role="status">
          <p>This computer needs to approve Tessera Drive before it can appear in {manager}. You can keep using Tessera in this window.</p>
        </div>
      )}
      <section className="drive-card">
        <div className="drive-row">
          <HardDrive size={22} />
          <div>
            <strong>Tessera Drive</strong>
            <p className="lede">
              {needsApproval && enabled
                ? "Waiting for this computer to approve Tessera Drive."
                : enabled
                  ? "Your files are available in the file manager."
                  : "Turn this on to see your files beside the folders already on this computer."}
            </p>
          </div>
        </div>
        <div className="sync-actions">
          {enabled ? (
            <>
              <button
                className="btn primary"
                type="button"
                disabled={needsApproval}
                onClick={() => void invoke("drive_open").catch((err) => onNotice(shown(err)))}
              >
                {status?.open_label ?? "Open in Files"}
              </button>
              <button className="btn" type="button" disabled={busy || !status} onClick={() => void toggle()}>
                {busy ? <><Loader2 size={14} className="spin" /> Turning off…</> : "Turn off Tessera Drive"}
              </button>
            </>
          ) : (
            <>
              <button className="btn primary" type="button" disabled={busy || !status} onClick={() => void toggle()}>
                {busy ? <><Loader2 size={14} className="spin" /> Turning on…</> : "Turn on Tessera Drive"}
              </button>
              <button className="btn" type="button" disabled>
                {status?.open_label ?? "Open in Files"}
              </button>
            </>
          )}
        </div>
      </section>
      <section className="drive-card">
        <h2>Space used on this computer</h2>
        <p className="lede">
          {formatBytes(used)} of {formatBytes(limit)} kept for recently opened files.
        </p>
        <div
          className="drive-bar"
          role="progressbar"
          aria-valuenow={pct}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-label="Space used for recently opened files"
        >
          <span style={{ width: `${pct}%` }} />
        </div>
        <label htmlFor="drive-cache-limit">Keep up to</label>
        <Choice
          id="drive-cache-limit"
          label="Keep up to"
          value={String(limit)}
          options={
            LIMITS.some((item) => item.value === String(limit))
              ? LIMITS
              : [...LIMITS, { value: String(limit), label: formatBytes(limit) }]
          }
          onChange={(value) => void setLimit(Number(value))}
        />
        <div className="sync-actions">
          <button className="btn" type="button" disabled={clearing} onClick={() => void clearCache()}>
            {clearing ? <><Loader2 size={14} className="spin" /> Removing…</> : "Remove downloaded copies"}
          </button>
        </div>
      </section>
    </div>
  );
}
