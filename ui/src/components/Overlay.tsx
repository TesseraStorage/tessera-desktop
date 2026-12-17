import type { ReactNode } from "react";
import { createPortal } from "react-dom";

/** A dimmed layer over the whole window, including the sidebar. */
export function Overlay({
  label,
  labelledBy,
  children,
}: {
  label?: string;
  labelledBy?: string;
  children: ReactNode;
}) {
  return createPortal(
    <div className="overlay" role="dialog" aria-label={label} aria-labelledby={labelledBy}>
      {children}
    </div>,
    document.body,
  );
}
