import { useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Info } from "lucide-react";

/** How far the icon sits from the left of the list, so the note lines up with it. */
export function explainIndent(iconLeft: number, listLeft: number): number {
  return Math.max(0, Math.round(iconLeft - listLeft));
}

/** A storage row with an explanation directly underneath, lined up with the icon. */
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
  const [hover, setHover] = useState(false);
  const [pinned, setPinned] = useState(false);
  const [indent, setIndent] = useState(0);
  const id = useId();
  const open = hover || pinned;

  useLayoutEffect(() => {
    if (!open || !anchor.current) return;
    const list = anchor.current.closest("dl");
    if (!list) return;
    const place = () => {
      if (!anchor.current || !list) return;
      setIndent(explainIndent(anchor.current.getBoundingClientRect().left, list.getBoundingClientRect().left));
    };
    place();
    window.addEventListener("resize", place);
    return () => window.removeEventListener("resize", place);
  }, [open]);

  useEffect(() => {
    if (!pinned) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") setPinned(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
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
          aria-describedby={open ? id : undefined}
          onMouseEnter={() => setHover(true)}
          onMouseLeave={() => setHover(false)}
          onFocus={() => setHover(true)}
          onBlur={() => setHover(false)}
          onClick={() => setPinned((value) => !value)}
        >
          <Info size={14} aria-hidden="true" />
        </button>
      </dt>
      <dd>{children}</dd>
      {open && (
        <p
          id={id}
          className="explain-inline"
          role="tooltip"
          style={{ marginLeft: indent, maxWidth: `min(360px, calc(100% - ${indent}px))` }}
        >
          {text}
        </p>
      )}
    </>
  );
}
