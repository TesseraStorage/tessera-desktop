export interface Crumb {
  label: string;
  path: string;
}

/** Which breadcrumb segments stay in the bar. The hidden ones go in the overflow menu. */
export function planCrumbs(crumbs: Crumb[], tight: boolean): { visible: Crumb[]; hidden: Crumb[] } {
  if (crumbs.length <= 3 && !tight) return { visible: crumbs, hidden: [] };
  if (crumbs.length <= 2) return { visible: crumbs, hidden: [] };
  const tail = tight ? 1 : 2;
  const hidden = crumbs.slice(1, crumbs.length - tail);
  if (hidden.length === 0) return { visible: crumbs, hidden: [] };
  return {
    visible: [crumbs[0], ...crumbs.slice(crumbs.length - tail)],
    hidden,
  };
}
