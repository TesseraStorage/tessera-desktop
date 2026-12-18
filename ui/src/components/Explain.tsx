import { useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Info } from "lucide-react";

export interface TipAnchor {
  left: number;
  top: number;
  bottom: number;
}

export interface TipViewport {
  width: number;
  height: number;
}

/** A floating note near the icon. It flips above the icon when the window edge, or the next section, is too close. */
export function placeTip(
  anchor: TipAnchor,
  viewport: TipViewport,
  tipWidth = 320,
  tipHeight = 72,
  stopBefore?: number,
): { top: number; left: number; width: number } {
  const margin = 12;
  const width = Math.max(120, Math.min(tipWidth, viewport.width - margin * 2));
  let left = anchor.left;
  if (left + width > viewport.width - margin) left = viewport.width - margin - width;
  if (left < margin) left = margin;
  let top = anchor.bottom + 8;
  if (top + tipHeight > viewport.height - margin) {
    top = Math.max(margin, anchor.top - 8 - tipHeight);
  } else if (stopBefore != null && top + tipHeight > stopBefore) {
    top = Math.max(margin, stopBefore - tipHeight);
  }
  return { top, left, width };
}

/** The next section heading under this control, so a note can stay inside its own section. */
export function headingBelow(node: HTMLElement): number | undefined {
  const root = node.closest(".account");
  if (!root) return undefined;
  const here = node.getBoundingClientRect().top;
  let stop: number | undefined;
  root.querySelectorAll("h2").forEach((heading) => {
    const top = heading.getBoundingClientRect().top;
    if (top > here + 8 && (stop == null || top < stop)) stop = top - 16;
  });
  return stop;
}

/** A storage row with an explanation that floats over the rows below it. */
export function ExplainRow({
  label,
  button,
  text,
  children,
}: {
  label: string;
  button: string;
  text: string;
  children: ReactNode;
}) {
  const anchor = useRef<HTMLButtonElement>(null);
  const tip = useRef<HTMLParagraphElement>(null);
  const [hover, setHover] = useState(false);
  const [pinned, setPinned] = useState(false);
  const [box, setBox] = useState<{ top: number; left: number; width: number } | null>(null);
  const id = useId();
  const open = hover || pinned;
  const placed = box != null;

  useLayoutEffect(() => {
    if (!open || !anchor.current) return;
    const place = () => {
      if (!anchor.current) return;
      const rect = anchor.current.getBoundingClientRect();
      const height = tip.current?.offsetHeight || 72;
      const next = placeTip(rect, { width: window.innerWidth, height: window.innerHeight }, 320, height, headingBelow(anchor.current));
      setBox((current) => (
        current && current.top === next.top && current.left === next.left && current.width === next.width
          ? current
          : next
      ));
    };
    place();
    window.addEventListener("resize", place);
    window.addEventListener("scroll", place, true);
    return () => {
      window.removeEventListener("resize", place);
      window.removeEventListener("scroll", place, true);
    };
  }, [open, text, placed]);

  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      setPinned(false);
      setHover(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open]);

  useEffect(() => {
    if (!pinned) return;
    const onDown = (event: MouseEvent) => {
      if (anchor.current?.contains(event.target as Node)) return;
      setPinned(false);
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [pinned]);

  return (
    <>
      <dt className="term">
        {label}
        <button
          type="button"
          className="icon-btn explain"
          ref={anchor}
          aria-label={button}
          aria-expanded={open}
          aria-pressed={pinned}
          aria-describedby={open ? id : undefined}
          onMouseEnter={() => setHover(true)}
          onMouseLeave={() => setHover(false)}
          onFocus={() => setHover(true)}
          onBlur={() => setHover(false)}
          onClick={() => setPinned((value) => !value)}
        >
          <Info size={14} aria-hidden="true" />
        </button>
        {open && box && (
          <p
            id={id}
            ref={tip}
            className="explain-pop"
            role="tooltip"
            style={{ top: box.top, left: box.left, width: box.width }}
          >
            {text}
          </p>
        )}
      </dt>
      <dd>{children}</dd>
    </>
  );
}
