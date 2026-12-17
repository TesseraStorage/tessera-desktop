import { LAND_PATH } from "../land";
import { arcPath, spreadDots } from "../map-geo";
import type { HomePoint } from "../here";

export interface MapPlace {
  latitude: number;
  longitude: number;
  pieces: number;
}

const WIDTH = 640;
const HEIGHT = 320;

/** Drop full-width slivers, and the straight edge that fills a band across the top. */
function usableLand(path: string): string {
  return path
    .split(/(?=M)/)
    .map((part) => {
      const nums = part.match(/-?\d+(?:\.\d+)?/g)?.map(Number) ?? [];
      if (nums.length < 6) return "";
      const pts: [number, number][] = [];
      for (let i = 0; i + 1 < nums.length; i += 2) pts.push([nums[i], nums[i + 1]]);
      let minX = Infinity;
      let maxX = -Infinity;
      let minY = Infinity;
      let maxY = -Infinity;
      for (const [x, y] of pts) {
        minX = Math.min(minX, x);
        maxX = Math.max(maxX, x);
        minY = Math.min(minY, y);
        maxY = Math.max(maxY, y);
      }
      if (maxX - minX > 500 && maxY - minY < 48) return "";
      const drop = new Set<number>();
      for (let i = 0; i < pts.length; i += 1) {
        const next = pts[(i + 1) % pts.length];
        const span = Math.abs(next[0] - pts[i][0]);
        if (span > 400 && next[1] < 55 && pts[i][1] < 55) {
          drop.add(i);
          drop.add((i + 1) % pts.length);
        }
      }
      const kept = pts.filter((_, index) => !drop.has(index));
      if (kept.length < 3) return "";
      return `M${kept.map(([x, y]) => `${x} ${y}`).join("L")}Z`;
    })
    .join("");
}

const LAND = usableLand(LAND_PATH);

function project(latitude: number, longitude: number): { x: number; y: number } {
  const x = ((longitude + 180) / 360) * WIDTH;
  const y = ((90 - latitude) / 180) * HEIGHT;
  return { x, y };
}

export function WorldMap({ places, home }: { places: MapPlace[]; home: HomePoint | null }) {
  const peak = Math.max(1, ...places.map((place) => place.pieces));
  const origin = home ? project(home.latitude, home.longitude) : null;
  const dots = spreadDots(
    places.map((place) => project(place.latitude, place.longitude)),
    origin,
    26,
  );
  return (
    <svg className="world" viewBox={`0 0 ${WIDTH} ${HEIGHT}`} role="img" aria-label="World map">
      <rect width={WIDTH} height={HEIGHT} className="ocean" rx="12" />
      {Array.from({ length: 3 }, (_, i) => (
        <line key={`h${i}`} x1="8" x2={WIDTH - 8} y1={(HEIGHT / 4) * (i + 1)} y2={(HEIGHT / 4) * (i + 1)} className="graticule" />
      ))}
      {Array.from({ length: 5 }, (_, i) => (
        <line key={`v${i}`} y1="8" y2={HEIGHT - 8} x1={(WIDTH / 6) * (i + 1)} x2={(WIDTH / 6) * (i + 1)} className="graticule" />
      ))}
      <path d={LAND} className="land" />
      {origin &&
        places.map((place, index) => {
          const dest = dots[index];
          const d = arcPath(origin.x, origin.y, dest.x, dest.y);
          if (!d) return null;
          return (
            <path
              key={`arc-${place.latitude},${place.longitude},${index}`}
              d={d}
              className="arc"
              pathLength={1}
            />
          );
        })}
      {places.map((place, index) => {
        const { x, y } = dots[index];
        const radius = 4 + (place.pieces / peak) * 7;
        return <circle key={`${place.latitude},${place.longitude},${index}`} cx={x} cy={y} r={radius} className="pin" />;
      })}
      {origin && (
        <g className="home">
          <polygon points={`${origin.x},${origin.y - 9} ${origin.x + 8},${origin.y} ${origin.x},${origin.y + 9} ${origin.x - 8},${origin.y}`} />
          <text className="you" x={origin.x - 30} y={origin.y - 12}>You</text>
        </g>
      )}
    </svg>
  );
}
