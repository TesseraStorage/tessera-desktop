/** Keep a floating menu fully inside the window, with a small margin. */
export function clampMenuPlace(
  x: number,
  y: number,
  width: number,
  height: number,
  viewportWidth: number,
  viewportHeight: number,
  margin = 8,
): { left: number; top: number } {
  const maxLeft = Math.max(margin, viewportWidth - width - margin);
  const maxTop = Math.max(margin, viewportHeight - height - margin);
  return {
    left: Math.min(Math.max(margin, x), maxLeft),
    top: Math.min(Math.max(margin, y), maxTop),
  };
}

export function menuItems(root: ParentNode | null): HTMLElement[] {
  if (!root) return [];
  return [...root.querySelectorAll<HTMLElement>('[role="menuitem"]:not([disabled])')];
}

export function moveMenuFocus(root: ParentNode | null, key: string): boolean {
  const items = menuItems(root);
  if (items.length === 0) return false;
  const current = items.findIndex((item) => item === document.activeElement);
  if (key === "Home") {
    items[0].focus();
    return true;
  }
  if (key === "End") {
    items[items.length - 1].focus();
    return true;
  }
  if (key === "ArrowDown") {
    const next = current < 0 ? 0 : (current + 1) % items.length;
    items[next].focus();
    return true;
  }
  if (key === "ArrowUp") {
    const next = current < 0 ? items.length - 1 : (current - 1 + items.length) % items.length;
    items[next].focus();
    return true;
  }
  return false;
}
