import { cloneElement, useLayoutEffect, useRef, useState, type MouseEvent, type PointerEvent, type ReactElement, type Ref } from "react";
import { createPortal } from "react-dom";

type TipProps = {
  ref?: Ref<HTMLElement>;
  onMouseEnter?: (event: MouseEvent<HTMLElement>) => void;
  onMouseLeave?: (event: MouseEvent<HTMLElement>) => void;
  onPointerDown?: (event: PointerEvent<HTMLElement>) => void;
};

function assignRef(ref: Ref<HTMLElement> | undefined, node: HTMLElement | null) {
  if (typeof ref === "function") ref(node);
  else if (ref) ref.current = node;
}

/** A short label on the control itself, shifted so it stays inside the window. */
export function Tip({ text, children }: { text: string; children: ReactElement<TipProps> }) {
  const anchor = useRef<HTMLElement | null>(null);
  const bubble = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [place, setPlace] = useState({ top: 0, left: 0 });

  useLayoutEffect(() => {
    if (!open || !anchor.current || !bubble.current) return;
    const host = anchor.current.getBoundingClientRect();
    const tip = bubble.current.getBoundingClientRect();
    const margin = 8;
    let left = host.left + host.width / 2 - tip.width / 2;
    left = Math.max(margin, Math.min(left, window.innerWidth - tip.width - margin));
    let top = host.bottom + 6;
    if (top + tip.height > window.innerHeight - margin) top = Math.max(margin, host.top - tip.height - 6);
    setPlace({ top, left });
  }, [open, text]);

  const child = cloneElement(children, {
    ref: (node: HTMLElement | null) => {
      anchor.current = node;
      assignRef(children.props.ref, node);
    },
    onMouseEnter: (event: MouseEvent<HTMLElement>) => {
      children.props.onMouseEnter?.(event);
      setOpen(true);
    },
    onMouseLeave: (event: MouseEvent<HTMLElement>) => {
      children.props.onMouseLeave?.(event);
      setOpen(false);
    },
    onPointerDown: (event: PointerEvent<HTMLElement>) => {
      children.props.onPointerDown?.(event);
      setOpen(false);
    },
  });

  return (
    <>
      {child}
      {open &&
        createPortal(
          <div ref={bubble} className="tip" role="tooltip" style={{ top: place.top, left: place.left }}>
            {text}
          </div>,
          document.body,
        )}
    </>
  );
}
