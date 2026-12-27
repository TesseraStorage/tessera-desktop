import { useEffect, useState } from "react";
import { ChevronLeft, ChevronRight, X } from "lucide-react";
import { dismissViewer } from "../fullscreen";
import { createPortal } from "react-dom";
import { shown } from "../plain";
import { Player } from "./Player";
import { Tip } from "./Tip";
import type { Entry, PlayInfo } from "../types";

export function Viewer({
  items,
  index,
  onIndex,
  onClose,
  open,
}: {
  items: Entry[];
  index: number;
  onIndex: (index: number) => void;
  onClose: () => void;
  open: (entry: Entry) => Promise<PlayInfo>;
}) {
  const entry = items[index];
  const [info, setInfo] = useState<PlayInfo | null>(null);
  const [failed, setFailed] = useState<string | null>(null);

  function leave() {
    void dismissViewer(onClose);
  }

  useEffect(() => {
    if (!entry) return;
    let cancel = false;
    setInfo(null);
    setFailed(null);
    open(entry)
      .then((next) => {
        if (!cancel) setInfo(next);
      })
      .catch((err) => {
        if (!cancel) setFailed(shown(err));
      });
    return () => {
      cancel = true;
    };
  }, [entry, open]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        void dismissViewer(onClose);
      } else if ((event.key === " " || event.code === "Space") && entry?.media === "image") {
        event.preventDefault();
        void dismissViewer(onClose);
      } else if (event.key === "ArrowLeft" && index > 0) {
        event.preventDefault();
        onIndex(index - 1);
      } else if (event.key === "ArrowRight" && index + 1 < items.length) {
        event.preventDefault();
        onIndex(index + 1);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [entry, index, items.length, onClose, onIndex]);

  if (!entry) return null;
  const image = entry.media === "image";
  const atStart = index === 0;
  const atEnd = index + 1 >= items.length;

  const nav = (
    <>
      {!atStart && (
        <button className="viewer-nav prev" aria-label="Previous" onClick={() => onIndex(index - 1)}>
          <ChevronLeft size={28} />
        </button>
      )}
      {!atEnd && (
        <button className="viewer-nav next" aria-label="Next" onClick={() => onIndex(index + 1)}>
          <ChevronRight size={28} />
        </button>
      )}
    </>
  );

  return createPortal(
    <div className="viewer-backdrop">
      {image && (
        <section className="player" role="dialog" aria-label={entry.name}>
          <header className="viewer-title">
            <strong>{entry.name}</strong>
            <Tip text="Close"><button className="viewer-close" aria-label="Close" onClick={leave}><X size={20} /></button></Tip>
          </header>
          <div className="stage viewer-stage">
            {nav}
            {failed && <div className="buffer">{failed}</div>}
            {!info && !failed && <div className="buffer">Opening</div>}
            {info && <img className="viewer-image" src={info.url} alt="" />}
          </div>
        </section>
      )}
      {!image && info && <Player info={info} onClose={onClose} nav={nav} />}
      {!image && !info && (
        <section className="player" role="dialog" aria-label={entry.name}>
          <header className="viewer-title">
            <strong>{entry.name}</strong>
            <Tip text="Close"><button className="viewer-close" aria-label="Close" onClick={leave}><X size={20} /></button></Tip>
          </header>
          <div className="stage">
            {nav}
            <div className="buffer">{failed || "Opening"}</div>
          </div>
        </section>
      )}
    </div>,
    document.body,
  );
}
