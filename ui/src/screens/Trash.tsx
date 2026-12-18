import { useEffect, useState } from "react";
import { Loader2 } from "lucide-react";
import { invoke, listenBulk } from "../api";
import { libraryChanged } from "../library";
import { Overlay } from "../components/Overlay";
import { holdWindowFullscreen } from "../fullscreen";
import { emptyTrashConfirm, emptyTrashResult, emptyingTrash, withoutIds, type BulkReport } from "../bulk";
import { formatBytes, formatDay, formatWhen } from "../format";
import type { Entry } from "../types";

export function TrashScreen({ onNotice }: { onNotice: (message: string) => void }) {
  const [entries, setEntries] = useState<Entry[]>([]);
  const [confirming, setConfirming] = useState(false);
  const [emptying, setEmptying] = useState(false);
  const [done, setDone] = useState(0);
  const [total, setTotal] = useState(0);
  const [restoring, setRestoring] = useState<string | null>(null);

  useEffect(() => {
    invoke<Entry[]>("trash_list").then(setEntries).catch(() => onNotice("Couldn't open Trash. Try again."));
  }, [onNotice]);

  useEffect(() => {
    if (!confirming) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        void holdWindowFullscreen();
        setConfirming(false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [confirming]);

  async function reload() {
    const next = await invoke<Entry[]>("trash_list").catch(() => null);
    if (next) setEntries(next);
  }

  async function confirmEmpty() {
    const count = entries.length;
    if (count === 0 || emptying) return;
    setConfirming(false);
    setEmptying(true);
    setDone(0);
    setTotal(count);
    const stop = await listenBulk("trash-emptied", (tick) => {
      setDone(tick.done);
      setTotal(tick.total || count);
      if (tick.removed) setEntries((current) => withoutIds(current, [tick.key]));
    });
    try {
      const report = await invoke<BulkReport>("trash_empty");
      const failed = report?.failed ?? [];
      await reload();
      libraryChanged();
      onNotice(emptyTrashResult(failed.length, report?.total ?? count));
    } catch {
      await reload();
      onNotice("Couldn't empty Trash. Try again.");
    } finally {
      stop();
      setEmptying(false);
    }
  }

  async function restore(entry: Entry) {
    if (!entry.object_id || emptying || restoring) return;
    setRestoring(entry.object_id);
    onNotice("Restoring…");
    try {
      await invoke("trash_restore", { objectId: entry.object_id });
      libraryChanged();
      onNotice("Restored.");
    } catch {
      onNotice("Couldn't restore that file. It is still in Trash.");
    } finally {
      await reload();
      setRestoring(null);
    }
  }

  const busy = emptying || restoring !== null;

  async function deleteForever(entry: Entry) {
    if (!entry.object_id || busy) return;
    setRestoring(entry.object_id);
    try {
      await invoke("trash_delete", { objectId: entry.object_id });
      libraryChanged();
      onNotice("Deleted.");
    } catch {
      onNotice("Couldn't delete that file. It is still in Trash.");
    } finally {
      await reload();
      setRestoring(null);
    }
  }

  return (
    <div className="content account trash-page">
      <div className="toolbar" style={{ paddingLeft: 0 }}>
        <h1 style={{ marginRight: "auto" }}>Trash</h1>
        <button className="btn danger-fill" disabled={entries.length === 0 || busy} onClick={() => setConfirming(true)}>
          {emptying ? <><Loader2 size={14} className="spin" /> Emptying trash…</> : "Empty trash"}
        </button>
      </div>
      {entries.length > 0 && <p className="lede trash-rule">Files stay in Trash until you delete them permanently.</p>}
      {emptying && (
        <div className="banner progress" role="status">
          <Loader2 size={16} className="spin" />
          <p>{emptyingTrash(done, total)}</p>
        </div>
      )}
      {entries.length === 0 && !emptying && <div className="empty"><div><h2>Trash is empty</h2><p>Files stay in Trash until you delete them permanently.</p></div></div>}
      <div className="list trash-list">
        {entries.map((entry) => (
          <div className="list-row plain" key={entry.object_id || entry.path}>
            <strong>{entry.name}</strong>
            <span className="meta trash-meta">
              <span className="size">{formatBytes(entry.size)}</span>
              <span className="when long">Deleted {formatWhen(entry.updated)}</span>
              <span className="when short">Deleted {formatDay(entry.updated)}</span>
            </span>
            <span className="row trash-actions">
              <button className="btn" disabled={busy} onClick={() => restore(entry)}>
                {restoring === entry.object_id ? <><Loader2 size={14} className="spin" /> Restoring…</> : "Restore"}
              </button>
              <button className="btn danger" disabled={busy} onClick={() => void deleteForever(entry)}>Delete forever</button>
            </span>
          </div>
        ))}
      </div>
      {confirming && (
        <Overlay labelledBy="empty-trash-title">
          <div className="prompt">
            <h2 id="empty-trash-title">Empty trash</h2>
            <p className="lede">{emptyTrashConfirm(entries.length)}</p>
            <div className="actions">
              <button type="button" className="btn" autoFocus onClick={() => setConfirming(false)}>Cancel</button>
              <button type="button" className="btn danger" onClick={() => void confirmEmpty()}>Empty trash</button>
            </div>
          </div>
        </Overlay>
      )}
    </div>
  );
}
