import { useCallback, useEffect, useState } from "react";
import { HardDrive } from "lucide-react";
import { invoke } from "../api";
import { formatBytes } from "../format";
import { shown } from "../plain";
import type { Account, DriveStatus } from "../types";

const LIMITS = [
  { bytes: 512 * 1024 * 1024, label: "512 MB" },
  { bytes: 2 * 1024 * 1024 * 1024, label: "2 GB" },
  { bytes: 8 * 1024 * 1024 * 1024, label: "8 GB" },
];

function pillClass(phase: string): string {
  if (phase === "Connected") return "drive-pill on";
  if (phase === "Read-only" || phase === "Approval needed") return "drive-pill warn";
  if (phase === "Connecting" || phase === "Paused") return "drive-pill wait";
  return "drive-pill";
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
  const lowBalance = Boolean(account && !account.gate.can_upload);
  const enabled = Boolean(status && status.phase !== "Off");
  const needsApproval = Boolean(status?.needs_approval);

  const refresh = useCallback(async () => {
    try {
      setStatus(await invoke<DriveStatus>("drive_status"));
    } catch (err) {
      onNotice(shown(err));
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
    try {
      setStatus(await invoke<DriveStatus>("drive_clear_cache"));
    } catch (err) {
      onNotice(shown(err));
    }
  }

  const used = status?.cache_used ?? 0;
  const limit = status?.cache_limit ?? 2 * 1024 * 1024 * 1024;
  const pct = limit > 0 ? Math.min(100, Math.round((used / limit) * 100)) : 0;
  const phase = needsApproval && enabled
    ? "Approval needed"
    : lowBalance && enabled
      ? "Read-only"
      : status?.phase === "Read-only — add funds to save changes"
        ? "Read-only"
        : (status?.phase ?? "Off");

  return (
    <div className="content drive-screen">
      <div className="sync-head">
        <div>
          <h1>Drive</h1>
          <p className="lede">Open your Tessera files in this computer’s file manager. Files download when you open them.</p>
        </div>
        <span className={pillClass(phase)}>{phase}</span>
      </div>
      {(lowBalance || phase.startsWith("Read-only")) && (
        <div className="banner" role="status">
          <p>You can still open files. Saving changes waits until you add funds.</p>
        </div>
      )}
      {status?.needs_approval && (
        <div className="banner" role="status">
          <p>This computer needs to approve Tessera Drive before it can appear in Finder. You can keep using Tessera in this window.</p>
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
                Turn off Tessera Drive
              </button>
            </>
          ) : (
            <>
              <button className="btn primary" type="button" disabled={busy || !status} onClick={() => void toggle()}>
                Turn on Tessera Drive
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
        <div className="drive-bar" aria-hidden="true">
          <span style={{ width: `${pct}%` }} />
        </div>
        <label htmlFor="drive-cache-limit">Keep up to</label>
        <select
          id="drive-cache-limit"
          value={String(limit)}
          onChange={(event) => void setLimit(Number(event.target.value))}
        >
          {LIMITS.map((item) => (
            <option key={item.bytes} value={item.bytes}>
              {item.label}
            </option>
          ))}
          {!LIMITS.some((item) => item.bytes === limit) && (
            <option value={limit}>{formatBytes(limit)}</option>
          )}
        </select>
        <div className="sync-actions">
          <button className="btn" type="button" onClick={() => void clearCache()}>
            Clear local cache
          </button>
        </div>
      </section>
    </div>
  );
}
