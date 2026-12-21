import { useCallback, useEffect, useState } from "react";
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

function statusLine(row: SyncRootStatus): string {
  if (row.paused || row.status === "Paused") return "Paused";
  if (row.status === "Syncing" && row.total > 0) return `Syncing ${row.done} of ${row.total}`;
  if (row.status === "Syncing") return "Syncing";
  if (row.status === "Needs attention") return "Needs attention";
  return "Up to date";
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
  const [localPath, setLocalPath] = useState("");
  const [remoteName, setRemoteName] = useState("");
  const [mode, setMode] = useState("two-way");
  const lowBalance = Boolean(account && !account.gate.can_upload);

  const refresh = useCallback(async () => {
    try {
      const [nextRows, nextConflicts] = await Promise.all([
        invoke<SyncRootStatus[]>("sync_status"),
        invoke<SyncConflict[]>("sync_conflicts"),
      ]);
      setRows(nextRows ?? []);
      setConflicts(nextConflicts ?? []);
    } catch (err) {
      onNotice(shown(err));
    }
  }, [onNotice]);

  useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => void refresh(), 2000);
    return () => window.clearInterval(timer);
  }, [refresh]);

  async function chooseFolder() {
    try {
      const picked = await invoke<string | null>("pick_sync_folder");
      if (!picked) return;
      setLocalPath(picked);
      if (!remoteName) {
        const parts = picked.replace(/\\/g, "/").split("/").filter(Boolean);
        setRemoteName(parts[parts.length - 1] ?? "");
      }
    } catch (err) {
      onNotice(shown(err));
    }
  }

  async function addFolder() {
    try {
      await invoke("sync_add", { localPath, remotePrefix: remoteName, mode });
      setAdding(false);
      setLocalPath("");
      setRemoteName("");
      setMode("two-way");
      await refresh();
    } catch (err) {
      onNotice(shown(err));
    }
  }

  return (
    <div className="content sync-screen">
      <div className="sync-head">
        <div>
          <h1>Sync</h1>
          <p className="lede">Keep a folder on this computer in step with a folder on Tessera.</p>
        </div>
        <button className="btn primary" type="button" onClick={() => setAdding(true)}>
          Add a folder
        </button>
      </div>
      {lowBalance && (
        <div className="banner" role="status">
          <p>Uploads paused until you top up. Downloads still work.</p>
        </div>
      )}
      {rows.length === 0 ? (
        <div className="sync-empty">
          <FolderSync size={28} />
          <p>No folders are being kept in sync yet.</p>
        </div>
      ) : (
        <ul className="sync-list">
          {rows.map((row) => (
            <li key={row.id} className="sync-card">
              <div>
                <strong>{row.local_path}</strong>
                <p className="lede">
                  {modeLabel(row.mode)} with {row.remote_name}
                </p>
                <p className={`sync-status${row.status === "Needs attention" ? " warn" : ""}`}>
                  {statusLine(row)}
                  {row.detail && row.detail !== statusLine(row) ? ` · ${row.detail}` : ""}
                </p>
              </div>
              <div className="sync-actions">
                <button
                  className="btn"
                  type="button"
                  onClick={() =>
                    void invoke("sync_pause", { id: row.id, paused: !row.paused }).then(refresh)
                  }
                >
                  {row.paused ? <Play size={14} /> : <Pause size={14} />}
                  {row.paused ? "Resume" : "Pause"}
                </button>
                <button
                  className="btn"
                  type="button"
                  onClick={() => void invoke("sync_now", { id: row.id }).then(refresh)}
                >
                  <RefreshCw size={14} /> Sync now
                </button>
                <button
                  className="btn danger"
                  type="button"
                  onClick={() => void invoke("sync_remove", { id: row.id }).then(refresh)}
                >
                  Stop syncing
                </button>
              </div>
            </li>
          ))}
        </ul>
      )}
      {conflicts.length > 0 && (
        <section className="sync-conflicts">
          <h2>Copies that need a look</h2>
          <p className="lede">Both sides changed the same file, so Tessera kept both copies.</p>
          <ul>
            {conflicts.map((item) => (
              <li key={`${item.root_id}:${item.original}`}>
                <div>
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
                    onClick={() =>
                      void invoke("sync_dismiss_conflict", {
                        rootId: item.root_id,
                        original: item.original,
                      }).then(refresh)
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
        <Overlay label="Add a folder to sync">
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
              <input id="sync-local" value={localPath} readOnly placeholder="Choose a folder" />
              <button className="btn" type="button" onClick={() => void chooseFolder()}>
                Choose
              </button>
            </div>
            <label htmlFor="sync-remote">Name on Tessera</label>
            <input
              id="sync-remote"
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
            <div className="actions">
              <button className="btn primary" type="submit" disabled={!localPath || !remoteName.trim()}>
                Start syncing
              </button>
              <button className="btn" type="button" onClick={() => setAdding(false)}>
                Cancel
              </button>
            </div>
          </form>
        </Overlay>
      )}
    </div>
  );
}
