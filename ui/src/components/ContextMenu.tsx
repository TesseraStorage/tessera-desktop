import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { holdWindowFullscreen } from "../fullscreen";
import { clampMenuPlace, menuItems, moveMenuFocus } from "../menuPlace";

/** Right-click menu clamped to the window, with arrow-key focus. */
export function ContextMenu({
  x,
  y,
  onClose,
  children,
}: {
  x: number;
  y: number;
  onClose: () => void;
  children: ReactNode;
}) {
  const menuRef = useRef<HTMLDivElement>(null);
  const [place, setPlace] = useState({ left: x, top: y });

  useLayoutEffect(() => {
    const menu = menuRef.current;
    const width = menu?.offsetWidth ?? 188;
    const height = menu?.offsetHeight ?? 0;
    setPlace(clampMenuPlace(x, y, width, height, window.innerWidth, window.innerHeight));
  }, [x, y, children]);

  useEffect(() => {
    menuItems(menuRef.current)[0]?.focus();
  }, [place.left, place.top]);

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

  return (
    <>
      <button className="menu-backdrop" aria-label="Close menu" onClick={onClose} />
      <div ref={menuRef} className="menu" role="menu" style={{ left: place.left, top: place.top }}>
        {children}
      </div>
    </>
  );
}
