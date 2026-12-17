/** Nudge dots that would sit on each other, or on the mark for this computer. */
export function spreadDots(
  dots: { x: number; y: number }[],
  origin: { x: number; y: number } | null,
  gap = 16,
): { x: number; y: number }[] {
  const placed: { x: number; y: number }[] = [];
  for (const dot of dots) {
    let x = dot.x;
    let y = dot.y;
    for (let step = 0; step < 8; step += 1) {
      const onOrigin = origin !== null && Math.hypot(origin.x - x, origin.y - y) < gap;
      const onOther = placed.some((other) => Math.hypot(other.x - x, other.y - y) < gap);
      if (!onOrigin && !onOther) break;
      const angle = Math.PI / 2 + step * (Math.PI / 4);
      x = dot.x + Math.cos(angle) * (gap + 8);
      y = dot.y + Math.sin(angle) * (gap + 8);
    }
    placed.push({ x, y });
  }
  return placed;
}

/** A curve between two dots on the map, bowing toward the top. */
export function arcPath(x1: number, y1: number, x2: number, y2: number): string | null {
  const dx = x2 - x1;
  const dy = y2 - y1;
  const dist = Math.hypot(dx, dy);
  if (dist < 2) return null;
  const ax = x1;
  const bx = x2;
  const mx = (ax + bx) / 2;
  const my = (y1 + y2) / 2;
  let nx = -dy / dist;
  let ny = dx / dist;
  if (ny > 0) {
    nx = -nx;
    ny = -ny;
  }
  const lift = Math.min(70, dist * 0.22);
  const cx = mx + nx * lift;
  const cy = my + ny * lift;
  return `M ${ax.toFixed(1)} ${y1.toFixed(1)} Q ${cx.toFixed(1)} ${cy.toFixed(1)} ${bx.toFixed(1)} ${y2.toFixed(1)}`;
}
