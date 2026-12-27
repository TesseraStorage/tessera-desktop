import { useEffect, useRef, useState, type ReactNode } from "react";
import { Maximize, Pause, Play, Volume2, VolumeX, X } from "lucide-react";
import { dismissViewer, enterVideoFullscreen, restoreAppWindow } from "../fullscreen";
import { shown } from "../plain";
import { Tip } from "./Tip";
import type { PlayInfo } from "../types";

const MIME_CANDIDATES = [
  'video/mp4; codecs="avc1.640028,mp4a.40.2"',
  'video/mp4; codecs="avc1.4D401F,mp4a.40.2"',
  'video/mp4; codecs="avc1.42E01E,mp4a.40.2"',
  'video/mp4; codecs="avc1.640028"',
  'video/mp4; codecs="avc1.42E01E"',
];

function supportedMime(): string | null {
  if (typeof MediaSource === "undefined") return null;
  return MIME_CANDIDATES.find((mime) => MediaSource.isTypeSupported(mime)) ?? null;
}

function clock(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "0:00";
  const whole = Math.floor(seconds);
  const m = Math.floor(whole / 60);
  const s = whole % 60;
  return `${m}:${s.toString().padStart(2, "0")}`;
}

export function Player({ info, onClose, nav }: { info: PlayInfo; onClose: () => void; nav?: ReactNode }) {
  const videoRef = useRef<HTMLVideoElement>(null);
  const playerRef = useRef<HTMLElement>(null);
  const [buffering, setBuffering] = useState(true);
  const [failed, setFailed] = useState<string | null>(null);
  const [src, setSrc] = useState(info.url);
  const [playing, setPlaying] = useState(true);
  const [muted, setMuted] = useState(true);
  const [time, setTime] = useState(0);

  useEffect(() => {
    const el = videoRef.current;
    if (!el) return;
    setFailed(null);
    setBuffering(true);
    if (info.native) {
      el.src = src;
      return;
    }
    const mime = supportedMime();
    if (!mime || typeof MediaSource === "undefined") {
      el.src = src;
      return;
    }
    let cancelled = false;
    const mediaSource = new MediaSource();
    const objectUrl = URL.createObjectURL(mediaSource);
    el.src = objectUrl;
    const onOpen = async () => {
      try {
        const buffer = mediaSource.addSourceBuffer(mime);
        if (info.duration_s && info.duration_s > 0) {
          mediaSource.duration = info.duration_s;
        }
        const response = await fetch(src);
        if (!response.ok || !response.body) {
          throw new Error("playback stream did not start");
        }
        const reader = response.body.getReader();
        while (!cancelled) {
          const { done, value } = await reader.read();
          if (done) break;
          if (!value?.byteLength) continue;
          await new Promise<void>((resolve, reject) => {
            const finish = () => resolve();
            buffer.addEventListener("updateend", finish, { once: true });
            buffer.addEventListener("error", () => reject(new Error("media buffer failed")), { once: true });
            buffer.appendBuffer(value);
          });
          if (el.paused && el.readyState >= 2) {
            await el.play().catch(() => undefined);
          }
        }
        if (!cancelled && mediaSource.readyState === "open") {
          try { mediaSource.endOfStream(); } catch { /* already ended */ }
        }
      } catch (err) {
        if (!cancelled) {
          setBuffering(false);
          setFailed(err instanceof Error ? shown(err) : "This video could not be played.");
        }
      }
    };
    mediaSource.addEventListener("sourceopen", onOpen);
    return () => {
      cancelled = true;
      URL.revokeObjectURL(objectUrl);
    };
  }, [src, info.native, info.duration_s]);

  function seekTo(time: number) {
    const next = Math.max(0, time);
    setTime(next);
    setBuffering(true);
    if (info.native && videoRef.current) {
      videoRef.current.currentTime = next;
      setBuffering(false);
      return;
    }
    setSrc(`${info.url.split("?")[0]}?ss=${next.toFixed(3)}&n=${Date.now()}`);
  }

  function togglePlay() {
    const el = videoRef.current;
    if (!el) return;
    if (el.paused) {
      void el.play();
      setPlaying(true);
    } else {
      el.pause();
      setPlaying(false);
    }
  }

  async function close() {
    await dismissViewer(onClose);
  }

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement;
      if (target.tagName === "INPUT" || target.tagName === "TEXTAREA") return;
      if (event.key === " " || event.key === "k") {
        event.preventDefault();
        togglePlay();
      } else if (event.key === "f") {
        event.preventDefault();
        if (document.fullscreenElement) void restoreAppWindow();
        else void enterVideoFullscreen(playerRef.current);
      } else if (event.key === "m") {
        setMuted((value) => !value);
      } else if (event.key === "Escape") {
        event.preventDefault();
        void close();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  const duration = info.duration_s || videoRef.current?.duration || 0;

  return (
    <section className="player" role="dialog" aria-label={info.name} ref={playerRef}>
      <header className="viewer-title">
        <strong>{info.name}</strong>
        <Tip text="Close"><button className="viewer-close" aria-label="Close" onClick={() => void close()}><X size={20} /></button></Tip>
      </header>
      <div className="stage">
        {nav}
        <video
          ref={videoRef}
          autoPlay
          muted={muted}
          onWaiting={() => setBuffering(true)}
          onPlaying={() => { setBuffering(false); setPlaying(true); }}
          onPause={() => setPlaying(false)}
          onTimeUpdate={(event) => setTime(event.currentTarget.currentTime)}
          onCanPlay={() => setBuffering(false)}
          onClick={togglePlay}
          onError={() => {
            if (info.native) {
              setBuffering(false);
              setFailed("This video could not be played.");
            }
          }}
        />
        {buffering && !failed && <div className="buffer">Buffering</div>}
        {failed && <div className="buffer">{failed}</div>}
      </div>
      <div className="transport">
          <button className="icon-btn" aria-label={playing ? "Pause" : "Play"} onClick={togglePlay}>
            {playing ? <Pause size={16} /> : <Play size={16} />}
          </button>
          <span className="time">{clock(time)} / {clock(duration)}</span>
          <input
            aria-label="Position"
            type="range"
            min={0}
            max={duration || 0}
            step={0.5}
            value={Math.min(time, duration || time)}
            onChange={(event) => setTime(Number(event.target.value))}
            onMouseUp={(event) => seekTo(Number(event.currentTarget.value))}
            onKeyUp={(event) => seekTo(Number(event.currentTarget.value))}
          />
          <button className="icon-btn" aria-label={muted ? "Unmute" : "Mute"} onClick={() => setMuted((value) => !value)}>
            {muted ? <VolumeX size={16} /> : <Volume2 size={16} />}
          </button>
          <button
            className="icon-btn"
            aria-label="Full screen"
            onClick={() => {
              if (document.fullscreenElement) void restoreAppWindow();
              else void enterVideoFullscreen(playerRef.current);
            }}
          >
            <Maximize size={16} />
          </button>
      </div>
    </section>
  );
}
