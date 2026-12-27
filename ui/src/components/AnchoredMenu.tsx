import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { holdWindowFullscreen } from "../fullscreen";
import { clampMenuPlace, menuItems, moveMenuFocus } from "../menuPlace";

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
  const menuRef = useRef<HTMLDivElement>(null);
  const [place, setPlace] = useState<{ top: number; left: number } | null>(null);

  useLayoutEffect(() => {
    if (!anchor) return;
    const measure = () => {
      const rect = anchor.getBoundingClientRect();
      const menu = menuRef.current;
      const width = menu?.offsetWidth ?? 188;
      const height = menu?.offsetHeight ?? 0;
      const rawLeft = align === "right" ? rect.right - width : rect.left;
      const next = clampMenuPlace(rawLeft, rect.bottom + 6, width, height, window.innerWidth, window.innerHeight);
      setPlace((current) => (current && current.top === next.top && current.left === next.left ? current : { top: next.top, left: next.left }));
    };
    measure();
    window.addEventListener("resize", measure);
    window.addEventListener("scroll", measure, true);
    return () => {
      window.removeEventListener("resize", measure);
      window.removeEventListener("scroll", measure, true);
    };
  }, [anchor, align, place]);

  useEffect(() => {
    const first = menuItems(menuRef.current)[0];
    first?.focus();
  }, [place]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopImmediatePropagation();
        void holdWindowFullscreen();
        onClose();
        return;
      }
      if (event.key === "Enter" || event.key === " ") {
        const active = document.activeElement;
        if (active instanceof HTMLElement && menuRef.current?.contains(active) && active.getAttribute("role") === "menuitem") {
          event.preventDefault();
          active.click();
        }
        return;
      }
      if (moveMenuFocus(menuRef.current, event.key)) {
        event.preventDefault();
        event.stopImmediatePropagation();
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
        ref={menuRef}
        className="menu"
        role="menu"
        style={{
          top: place.top,
          left: place.left,
        }}
      >
        {children}
      </div>
    </>,
    document.body,
  );
}
