import { useCallback, useEffect, useMemo, useState, type RefObject } from "react";
import {
  GRID_GAP,
  LIST_GAP,
  VIRTUAL_OVERSCAN,
  columnCount,
  rowOffset,
  virtualRange,
  type VirtualRange,
} from "./virtual";

const GRID_ROW = 168;
const GRID_ROW_SEARCH = 188;
const LIST_ROW = 61;
const LIST_ROW_SEARCH = 74;

export function useVirtualFiles({
  scrollerRef,
  count,
  view,
  searching,
}: {
  scrollerRef: RefObject<HTMLElement | null>;
  count: number;
  view: "grid" | "list";
  searching: boolean;
}) {
  const [scrollTop, setScrollTop] = useState(0);
  const [viewport, setViewport] = useState({ width: 0, height: 0 });
  const [rowHeight, setRowHeight] = useState(view === "grid" ? GRID_ROW : LIST_ROW);

  const measure = useCallback(() => {
    const scroller = scrollerRef.current;
    if (!scroller) return;
    const style = getComputedStyle(scroller);
    const padX = (parseFloat(style.paddingLeft) || 0) + (parseFloat(style.paddingRight) || 0);
    setViewport({
      width: Math.max(0, scroller.clientWidth - padX),
      height: scroller.clientHeight,
    });
    setScrollTop(scroller.scrollTop);
    const sample = scroller.querySelector<HTMLElement>(view === "grid" ? ".tile" : ".list-row");
    if (sample) {
      const next = Math.round(sample.getBoundingClientRect().height);
      if (next > 0) setRowHeight(next);
    }
  }, [scrollerRef, view]);

  useEffect(() => {
    setRowHeight(view === "grid" ? (searching ? GRID_ROW_SEARCH : GRID_ROW) : searching ? LIST_ROW_SEARCH : LIST_ROW);
  }, [view, searching]);

  useEffect(() => {
    const scroller = scrollerRef.current;
    if (!scroller) return;
    measure();
    const onScroll = () => setScrollTop(scroller.scrollTop);
    scroller.addEventListener("scroll", onScroll, { passive: true });
    const observer = new ResizeObserver(() => measure());
    observer.observe(scroller);
    return () => {
      scroller.removeEventListener("scroll", onScroll);
      observer.disconnect();
    };
  }, [measure, scrollerRef, count, view, searching]);

  const columns = view === "grid" ? columnCount(viewport.width) : 1;
  const gap = view === "grid" ? GRID_GAP : LIST_GAP;
  const range: VirtualRange = useMemo(
    () =>
      virtualRange({
        count,
        columns,
        rowHeight,
        gap,
        scrollTop,
        viewportHeight: viewport.height,
        overscan: VIRTUAL_OVERSCAN,
      }),
    [count, columns, rowHeight, gap, scrollTop, viewport.height],
  );

  const scrollToIndex = useCallback(
    (index: number) => {
      const scroller = scrollerRef.current;
      if (!scroller || count <= 0) return;
      const cols = Math.max(1, columns);
      const row = Math.floor(index / cols);
      const top = rowOffset(row, rowHeight, gap);
      const bottom = top + rowHeight;
      const viewTop = scroller.scrollTop;
      const viewBottom = viewTop + scroller.clientHeight;
      if (top < viewTop) scroller.scrollTop = top;
      else if (bottom > viewBottom) scroller.scrollTop = Math.max(0, bottom - scroller.clientHeight);
      setScrollTop(scroller.scrollTop);
    },
    [scrollerRef, count, columns, rowHeight, gap],
  );

  return { range, columns, rowHeight, gap, scrollToIndex, measure };
}
