import { useEffect, useRef, useState, type DragEvent } from "react";
import { planCrumbs, type Crumb } from "../crumbs";
import { AnchoredMenu } from "./AnchoredMenu";

export function Crumbs({
  crumbs,
  dropTarget,
  onOpen,
  onDragOver,
  onDrop,
}: {
  crumbs: Crumb[];
  dropTarget: string | null;
  onOpen: (path: string) => void;
  onDragOver: (event: DragEvent, path: string) => void;
  onDrop: (event: DragEvent, path: string) => void;
}) {
  const row = useRef<HTMLDivElement>(null);
  const moreAnchor = useRef<HTMLButtonElement>(null);
  const [tight, setTight] = useState(false);
  const [menu, setMenu] = useState(false);
  const plan = planCrumbs(crumbs, tight || crumbs.length > 4);

  useEffect(() => {
    setTight(false);
  }, [crumbs]);

  useEffect(() => {
    const el = row.current;
    if (!el || tight) return;
    const measure = () => {
      if (el.scrollWidth > el.clientWidth + 1) setTight(true);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [crumbs, tight, plan.hidden.length]);

  function crumbButton(crumb: Crumb) {
    return (
      <button
        key={crumb.path || "root"}
        className={dropTarget === crumb.path ? "drop-target" : undefined}
        data-drop-folder={crumb.path}
        title={crumb.label}
        onClick={() => {
          setMenu(false);
          onOpen(crumb.path);
        }}
        onDragOver={(event) => onDragOver(event, crumb.path)}
        onDrop={(event) => onDrop(event, crumb.path)}
      >
        {crumb.path ? `/ ${crumb.label}` : crumb.label}
      </button>
    );
  }

  return (
    <div className="crumbs" ref={row}>
      {crumbButton(plan.visible[0])}
      {plan.hidden.length > 0 && (
        <span className="crumb-more">
          <button ref={moreAnchor} className="crumb-overflow" aria-expanded={menu} aria-label="More folders" onClick={() => setMenu((open) => !open)}>
            / …
          </button>
          {menu && (
            <AnchoredMenu anchor={moreAnchor.current} onClose={() => setMenu(false)}>
              {plan.hidden.map((crumb) => (
                <button
                  key={crumb.path}
                  role="menuitem"
                  data-drop-folder={crumb.path}
                  onClick={() => {
                    setMenu(false);
                    onOpen(crumb.path);
                  }}
                  onDragOver={(event) => onDragOver(event, crumb.path)}
                  onDrop={(event) => onDrop(event, crumb.path)}
                >
                  {crumb.label}
                </button>
              ))}
            </AnchoredMenu>
          )}
        </span>
      )}
      {plan.visible.slice(1).map((crumb) => crumbButton(crumb))}
    </div>
  );
}
