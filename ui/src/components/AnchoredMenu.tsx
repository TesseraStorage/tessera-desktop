import { useEffect, useLayoutEffect, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { holdWindowFullscreen } from "../fullscreen";

/** A menu drawn over the page, anchored to a button, so a scrolling pane cannot clip it. */
export function AnchoredMenu({
  anchor,
  align = "left",
  onClose,
  children,
}: {
  anchor: HTMLElement | null;
  align?: "left" | "right";
  onClose: () => void;
  children: ReactNode;
}) {
  const [place, setPlace] = useState<{ top: number; left: number; right: number } | null>(null);

  useLayoutEffect(() => {
    if (!anchor) return;
    const measure = () => {
      const rect = anchor.getBoundingClientRect();
      setPlace({
        top: rect.bottom + 6,
        left: rect.left,
        right: window.innerWidth - rect.right,
      });
    };
    measure();
    window.addEventListener("resize", measure);
    window.addEventListener("scroll", measure, true);
    return () => {
      window.removeEventListener("resize", measure);
      window.removeEventListener("scroll", measure, true);
    };
  }, [anchor]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopImmediatePropagation();
        void holdWindowFullscreen();
        onClose();
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);

  if (!anchor || !place) return null;
  return createPortal(
    <>
      <button className="menu-backdrop" aria-label="Close menu" onClick={onClose} />
      <div
        className="menu"
        role="menu"
        style={{
          top: place.top,
          left: align === "left" ? place.left : undefined,
          right: align === "right" ? place.right : undefined,
        }}
      >
        {children}
      </div>
    </>,
    document.body,
  );
}
