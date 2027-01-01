import { useState, useEffect, useLayoutEffect, useRef } from "react";
import { ChevronDown, MapPin, Pause, Play, RotateCcw, X } from "lucide-react";
import { invoke } from "../api";
import { holdWindowFullscreen } from "../fullscreen";
import { Overlay } from "./Overlay";
import { Tip } from "./Tip";
import { homePoint, type HomePoint } from "../here";
import { plainTransferError } from "../moveCopy";
import { transferProgress, transferStatus, transferSummary } from "../transferStatus";
import { visibleTransfers } from "../transfers";
import { transferFileName, transferFolderLabel } from "../transferPlace";
import { WorldMap, type MapPlace } from "./WorldMap";
import type { Job } from "../types";

function finishing(job: Job): boolean {
  return (
    job.direction === "upload" &&
    (job.status === "finishing" ||
      (job.status === "running" && job.bytes_total > 0 && job.bytes_done >= job.bytes_total))
  );
}

function extraError(job: Job): string {
  const error = plainTransferError(job.error?.trim() ?? "");
  if (!error) return "";
  const status = transferStatus(job).toLowerCase();
  if (status.includes(error.toLowerCase())) return "";
  if (job.status === "cancelled" && error.toLowerCase().includes("cancel")) return "";
  return ` · ${error}`;
}

function finished(job: Job): boolean {
  return job.status === "done" || job.status === "failed" || job.status === "cancelled";
}

function fileName(path: string): string {
  return transferFileName(path);
}

export function Queue({
  jobs,
  onAction,
}: {
  jobs: Job[];
  onAction: (id: string, action: string) => void;
}) {
  const [open, setOpen] = useState(() => typeof window === "undefined" || window.innerHeight > 640);
  const [compact, setCompact] = useState(() => typeof window !== "undefined" && window.innerHeight <= 640);
  const userExpanded = useRef(false);
  const [mapId, setMapId] = useState<string | null>(null);
  const [places, setPlaces] = useState<MapPlace[]>([]);
  const [home] = useState<HomePoint | null>(() => homePoint());
  const visible = visibleTransfers(jobs);
  const mapped = visible.find((job) => job.id === mapId) ?? null;
  const mappedFinished = mapped ? finished(mapped) : false;
  const summary = transferSummary(visible);
  const canClear = visible.some(finished);

  useEffect(() => {
    if (mapId && !jobs.some((job) => job.id === mapId)) setMapId(null);
  }, [jobs, mapId]);

  useLayoutEffect(() => {
    const pane = document.querySelector(".pane");
    const browser = document.querySelector(".browser");
    if (!pane) return;
    const apply = () => {
      const stackedDetails = Boolean(browser?.classList.contains("details-open") && browser.classList.contains("narrow"));
      const tight = pane.clientHeight < 520 || window.innerHeight <= 640 || stackedDetails;
      setCompact(tight);
      if (tight && !userExpanded.current) setOpen(false);
      if (!tight && !userExpanded.current) setOpen(true);
    };
    apply();
    const observer = new ResizeObserver(apply);
    observer.observe(pane);
    const mutations = browser ? new MutationObserver(apply) : null;
    if (browser && mutations) mutations.observe(browser, { attributes: true, attributeFilter: ["class"] });
    window.addEventListener("resize", apply);
    return () => {
      observer.disconnect();
      mutations?.disconnect();
      window.removeEventListener("resize", apply);
    };
  }, []);

  useEffect(() => {
    if (!mapId) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      void holdWindowFullscreen();
      setMapId(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [mapId]);

  useEffect(() => {
    if (!mapId) return;
    let cancel = false;
    const load = () => {
      invoke<MapPlace[]>("upload_places", { jobId: mapId })
        .then((next) => {
          if (!cancel) setPlaces(next);
        })
        .catch(() => {
          if (!cancel) setPlaces([]);
        });
    };
    load();
    if (mappedFinished) {
      return () => {
        cancel = true;
      };
    }
    const timer = window.setInterval(load, 1000);
    return () => {
      cancel = true;
      window.clearInterval(timer);
    };
  }, [mapId, mappedFinished]);

  if (visible.length === 0 && !mapped) return null;
  return (
    <section className={compact ? "queue compact" : "queue"} aria-label="Transfers" data-user-expanded={userExpanded.current ? "true" : "false"}>
      <header>
        <button type="button" className="collapse" aria-expanded={open} onClick={() => setOpen((value) => {
          const next = !value;
          userExpanded.current = next;
          return next;
        })}>
          <ChevronDown size={14} style={{ transform: open ? "none" : "rotate(-90deg)" }} /> Transfers
        </button>
        <span className="queue-count">{visible.length}</span>
        {summary ? <span className="queue-summary">{summary}</span> : null}
        {canClear ? <button type="button" className="queue-clear" onClick={() => onAction("", "clear")}>Clear finished</button> : null}
      </header>
      {open && (
        <div className="queue-list">
          {visible.map((job) => {
            const pct = job.bytes_total > 0 ? Math.min(100, (job.bytes_done / job.bytes_total) * 100) : 0;
            const secure = finishing(job);
            const bar = job.status === "done" || secure ? 100 : pct;
            const upload = job.direction === "upload";
            const syncRow = job.id.startsWith("sync-");
            const folder = transferFolderLabel(job.remote_path);
            const name = transferFileName(job.remote_path);
            return (
              <div className="job" key={job.id}>
                <div className="job-main">
                  <strong title={job.remote_path}>{name}</strong>
                  <div className="job-progress" title={[folder !== "Files" ? folder : "", transferStatus(job), transferProgress(job)].filter(Boolean).join(" · ")}>
                    {folder !== "Files" ? <span className="job-folder">{folder}</span> : null}
                    {folder !== "Files" ? <span aria-hidden="true">·</span> : null}
                    <span className="job-status">{transferStatus(job)}{extraError(job)}</span>
                    <span aria-hidden="true">·</span>
                    <span className="job-size">{transferProgress(job)}</span>
                  </div>
                  <div className="bar">{job.status !== "cancelled" ? <i style={{ width: `${bar}%` }} /> : null}</div>
                </div>
                <div className="job-actions">
                  {!syncRow && (job.status === "running" || job.status === "queued") && !secure ? (
                    <Tip text="Pause">
                      <button type="button" className="icon-btn" aria-label="Pause" onClick={() => onAction(job.id, "pause")}>
                        <Pause size={14} />
                      </button>
                    </Tip>
                  ) : null}
                  {!syncRow && job.status === "paused" ? (
                    <Tip text="Resume">
                      <button type="button" className="icon-btn" aria-label="Resume" onClick={() => onAction(job.id, "resume")}>
                        <Play size={14} />
                      </button>
                    </Tip>
                  ) : null}
                  {!syncRow && finished(job) && job.status !== "done" ? (
                    <Tip text="Retry">
                      <button type="button" className="icon-btn" aria-label="Retry" onClick={() => onAction(job.id, "retry")}>
                        <RotateCcw size={14} />
                      </button>
                    </Tip>
                  ) : null}
                  {upload ? (
                    <Tip text="Where it's going">
                      <button type="button" className="icon-btn" aria-label="Where it's going" onClick={() => setMapId(job.id)}>
                        <MapPin size={14} strokeWidth={2} aria-hidden="true" />
                      </button>
                    </Tip>
                  ) : null}
                  {!syncRow && !finished(job) ? (
                    <Tip text="Cancel">
                      <button type="button" className="icon-btn" aria-label="Cancel" onClick={() => onAction(job.id, "cancel")}>
                        <X size={14} />
                      </button>
                    </Tip>
                  ) : null}
                  {finished(job) ? (
                    <Tip text="Dismiss">
                      <button type="button" className="icon-btn" aria-label="Dismiss" onClick={() => onAction(job.id, "dismiss")}>
                        <X size={14} />
                      </button>
                    </Tip>
                  ) : null}
                </div>
              </div>
            );
          })}
        </div>
      )}
      {mapped && (
        <Overlay label="Where it's going" onClose={() => setMapId(null)}>
          <div className="prompt map-card">
            <div className="viewer-title">
              <h2>Where it's going</h2>
              <Tip text="Close"><button type="button" className="viewer-close" aria-label="Close" onClick={() => setMapId(null)}><X size={18} /></button></Tip>
            </div>
            <p className="lede">{fileName(mapped.remote_path)}</p>
            <p className="lede">
              {places.length === 0
                ? mappedFinished
                  ? "Location details are only shown for uploads from this session."
                  : "Starting upload…"
                : `Stored in ${places.length} ${places.length === 1 ? "place" : "places"}. A larger blue dot means more of the file is stored there.`}
              {places.length > 0 && home ? " Lines start at this computer and end at those places." : ""}
            </p>
            {places.length > 0 && <WorldMap places={places} home={home} />}
          </div>
        </Overlay>
      )}
    </section>
  );
}
