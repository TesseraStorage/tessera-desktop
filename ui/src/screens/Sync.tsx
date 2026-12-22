import { useCallback, useEffect, useRef, useState } from "react";
import { FolderSync, Pause, Play, RefreshCw } from "lucide-react";
import { invoke } from "../api";
import { Choice } from "../components/Choice";
import { Overlay } from "../components/Overlay";
import { shown } from "../plain";
import type { Account, SyncConflict, SyncRootStatus } from "../types";

const MODES = [
  { value: "two-way", label: "Two-way sync" },
  { value: "backup", label: "Backup only" },
  { value: "pull", label: "Download only" },
];

function modeLabel(mode: string): string {
  return MODES.find((item) => item.value === mode)?.label ?? "Two-way sync";
}

function folderName(path: string): string {
  const parts = path.replace(/\\/g, "/").split("/").filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

function statusLine(row: SyncRootStatus): string {
  if (row.paused || row.status === "Paused") return "Paused";
  if (row.status === "Syncing") return "Syncing";
  if (row.status === "Needs attention") return "Needs attention";
  return "Up to date";
}

function progressDetail(row: SyncRootStatus): string {
  if (row.status === "Syncing" && row.total > 0) {
    return `${row.done} of ${row.total} files`;
  }
  return row.detail;
}

export function SyncScreen({
  account,
  onNotice,
}: {
  account: Account | null;
  onNotice: (text: string) => void;
}) {
  const [rows, setRows] = useState<SyncRootStatus[]>([]);
  const [conflicts, setConflicts] = useState<SyncConflict[]>([]);
  const [adding, setAdding] = useState(false);
  const [stopping, setStopping] = useState<SyncRootStatus | null>(null);
  const [localPath, setLocalPath] = useState("");
  const [remoteName, setRemoteName] = useState("");
  const [mode, setMode] = useState("two-way");
  const [ready, setReady] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [addError, setAddError] = useState("");
  const [addingBusy, setAddingBusy] = useState(false);
  const lastPollError = useRef("");
  const lowBalance = Boolean(account && !account.gate.can_upload);
  const syncing = rows.some((row) => row.status === "Syncing");

  const refresh = useCallback(async () => {
    try {
      const [nextRows, nextConflicts] = await Promise.all([
        invoke<SyncRootStatus[]>("sync_status"),
        invoke<SyncConflict[]>("sync_conflicts"),
      ]);
      setRows(nextRows ?? []);
      setConflicts(nextConflicts ?? []);
      lastPollError.current = "";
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
    const timer = window.setInterval(() => void refresh(), syncing ? 500 : 2000);
    return () => window.clearInterval(timer);
  }, [refresh, syncing]);

  async function chooseFolder() {
    try {
      const picked = await invoke<string | null>("pick_sync_folder");
      if (!picked) return;
      setLocalPath(picked);
      setAddError("");
      if (!remoteName) {
        const parts = picked.replace(/\\/g, "/").split("/").filter(Boolean);
        setRemoteName(parts[parts.length - 1] ?? "");
      }
    } catch (err) {
      onNotice(shown(err));
    }
  }

  async function addFolder() {
    if (addingBusy) return;
    setAddingBusy(true);
    try {
      await invoke("sync_add", { localPath, remotePrefix: remoteName, mode });
      setAdding(false);
      setLocalPath("");
      setRemoteName("");
      setMode("two-way");
      setAddError("");
      await refresh();
    } catch (err) {
      setAddError(shown(err));
    } finally {
      setAddingBusy(false);
    }
  }

  async function run(id: string, work: () => Promise<unknown>) {
    setBusyId(id);
    try {
      await work();
      await refresh();
    } catch (err) {
      onNotice(shown(err));
    } finally {
      setBusyId(null);
    }
  }

  if (!ready) {
    return (
      <div className="content sync-screen">
        <h1>Sync</h1>
        <p className="lede" role="status">Loading synced folders…</p>
      </div>
    );
  }

  return (
    <div className="content sync-screen">
      <div className="sync-head">
        <div>
          <h1>Sync</h1>
          <p className="lede">Keep a folder on this computer in step with a folder on Tessera.</p>
        </div>
        <button className="btn primary" type="button" onClick={() => { setAdding(true); setAddError(""); }}>
          Add a folder
        </button>
      </div>
      {lowBalance && (
        <div className="banner" role="status">
          <p>Uploads paused until you top up. Downloads still work.</p>
          <button className="btn" type="button" onClick={() => void invoke("open_dashboard").catch((err) => onNotice(shown(err)))}>
            Top up
          </button>
        </div>
      )}
      {rows.length === 0 ? (
        <div className="sync-empty">
          <FolderSync size={28} />
          <p>No folders are being kept in sync yet.</p>
          <button className="btn primary" type="button" onClick={() => { setAdding(true); setAddError(""); }}>
            Add a folder
          </button>
        </div>
      ) : (
        <ul className="sync-list">
          {rows.map((row) => {
            const detail = progressDetail(row);
            const failures = row.failures ?? [];
            const pct = row.total > 0 ? Math.min(100, (row.done / row.total) * 100) : 0;
            return (
            <li key={row.id} className="sync-card">
              <div className="sync-copy">
                <strong>{folderName(row.local_path)}</strong>
                {row.local_path !== folderName(row.local_path) && (
                  <p className="lede sync-path" title={row.local_path}>
                    {row.local_path}
                  </p>
                )}
                <p className="lede">
                  {modeLabel(row.mode)} with {row.remote_name}
                </p>
                <p className={`sync-status${row.status === "Needs attention" ? " warn" : ""}`} role="status">
                  {statusLine(row)}
                  {detail && detail !== statusLine(row) ? ` · ${detail}` : ""}
                </p>
                {row.status === "Syncing" && row.total > 0 && (
                  <div className="bar sync-progress" aria-hidden="true">
                    <i style={{ width: `${pct}%` }} />
                  </div>
                )}
                {failures.length > 0 && (
                  <details className="sync-failures">
                    <summary>See which files need attention</summary>
                    <ul>
                      {failures.map((item) => (
                        <li key={item}>{item}</li>
                      ))}
                    </ul>
                  </details>
                )}
              </div>
              <div className="sync-actions">
                <button
                  className="btn"
                  type="button"
                  disabled={busyId === row.id}
                  onClick={() =>
                    void run(row.id, () => invoke("sync_pause", { id: row.id, paused: !row.paused }))
                  }
                >
                  {row.paused ? <Play size={14} /> : <Pause size={14} />}
                  {row.paused ? "Resume" : "Pause"}
                </button>
                <button
                  className="btn"
                  type="button"
                  disabled={busyId === row.id}
                  onClick={() => void run(row.id, () => invoke("sync_now", { id: row.id }))}
                >
                  <RefreshCw size={14} /> Sync now
                </button>
                <button
                  className="btn danger"
                  type="button"
                  disabled={busyId === row.id}
                  onClick={() => setStopping(row)}
                >
                  Stop syncing
                </button>
              </div>
            </li>
            );
          })}
        </ul>
      )}
      {conflicts.length > 0 && (
        <section className="sync-conflicts">
          <h2>Copies that need a look</h2>
          <p className="lede">Both sides changed the same file, so Tessera kept both copies.</p>
          <ul>
            {conflicts.map((item) => (
              <li key={`${item.root_id}:${item.original}`}>
                <div className="sync-copy">
                  <strong>{item.copy}</strong>
                  <p className="lede">Kept beside {item.original} in {item.folder}</p>
                </div>
                <div className="sync-actions">
                  <button
                    className="btn"
                    type="button"
                    onClick={() =>
                      void invoke("sync_open_folder", { id: item.root_id }).catch((err) =>
                        onNotice(shown(err)),
                      )
                    }
                  >
                    Open folder
                  </button>
                  <button
                    className="btn"
                    type="button"
                    disabled={busyId === item.root_id}
                    onClick={() =>
                      void run(item.root_id, () =>
                        invoke("sync_dismiss_conflict", {
                          rootId: item.root_id,
                          original: item.original,
                        }),
                      )
                    }
                  >
                    Dismiss
                  </button>
                </div>
              </li>
            ))}
          </ul>
        </section>
      )}
      {adding && (
        <Overlay label="Add a folder to sync" onClose={() => setAdding(false)}>
          <form
            className="prompt"
            onSubmit={(event) => {
              event.preventDefault();
              void addFolder();
            }}
          >
            <h2>Add a folder to sync</h2>
            <label htmlFor="sync-local">Folder on this computer</label>
            <div className="row">
              <input id="sync-local" type="text" value={localPath} readOnly placeholder="Choose a folder" />
              <button className="btn" type="button" onClick={() => void chooseFolder()}>
                Choose
              </button>
            </div>
            <label htmlFor="sync-remote">Name on Tessera</label>
            <input
              id="sync-remote"
              type="text"
              value={remoteName}
              onChange={(event) => setRemoteName(event.target.value)}
              placeholder="Documents"
            />
            <label htmlFor="sync-mode">How to sync</label>
            <Choice id="sync-mode" label="How to sync" value={mode} options={MODES} onChange={setMode} />
            <p className="lede">
              Two-way sync keeps both sides the same. Backup only sends files to Tessera. Download
              only brings files onto this computer.
            </p>
            {addError && <p className="sync-add-error" role="alert">{addError}</p>}
            <div className="actions">
              <button className="btn primary" type="submit" disabled={!localPath || !remoteName.trim() || addingBusy}>
                Start syncing
              </button>
              <button className="btn" type="button" onClick={() => setAdding(false)}>
                Cancel
              </button>
            </div>
          </form>
        </Overlay>
      )}
      {stopping && (
        <Overlay labelledBy="stop-sync-title" onClose={() => setStopping(null)}>
          <div className="prompt">
            <h2 id="stop-sync-title">Stop syncing</h2>
            <p className="lede">Stop syncing this folder? The files stay on this computer and on Tessera.</p>
            <div className="actions">
              <button className="btn" type="button" autoFocus onClick={() => setStopping(null)}>
                Cancel
              </button>
              <button
                className="btn danger"
                type="button"
                onClick={() => {
                  const id = stopping.id;
                  setStopping(null);
                  void run(id, () => invoke("sync_remove", { id }));
                }}
              >
                Stop syncing
              </button>
            </div>
          </div>
        </Overlay>
      )}
    </div>
  );
}
