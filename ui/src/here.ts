/** A city for a time zone. Rough, and only used to start the lines on the map. */
export interface HomePoint {
  latitude: number;
  longitude: number;
}

const CITIES: Record<string, HomePoint> = {
  UTC: { latitude: 51.48, longitude: -0.01 },
  "Etc/UTC": { latitude: 51.48, longitude: -0.01 },
  "Etc/GMT": { latitude: 51.48, longitude: -0.01 },
  GMT: { latitude: 51.48, longitude: -0.01 },
  "Europe/London": { latitude: 51.51, longitude: -0.13 },
  "Europe/Dublin": { latitude: 53.35, longitude: -6.26 },
  "Europe/Lisbon": { latitude: 38.72, longitude: -9.14 },
  "Europe/Paris": { latitude: 48.86, longitude: 2.35 },
  "Europe/Brussels": { latitude: 50.85, longitude: 4.35 },
  "Europe/Amsterdam": { latitude: 52.37, longitude: 4.9 },
  "Europe/Berlin": { latitude: 52.52, longitude: 13.41 },
  "Europe/Madrid": { latitude: 40.42, longitude: -3.7 },
  "Europe/Rome": { latitude: 41.9, longitude: 12.5 },
  "Europe/Zurich": { latitude: 47.38, longitude: 8.54 },
  "Europe/Vienna": { latitude: 48.21, longitude: 16.37 },
  "Europe/Prague": { latitude: 50.08, longitude: 14.44 },
  "Europe/Warsaw": { latitude: 52.23, longitude: 21.01 },
  "Europe/Stockholm": { latitude: 59.33, longitude: 18.07 },
  "Europe/Oslo": { latitude: 59.91, longitude: 10.75 },
  "Europe/Copenhagen": { latitude: 55.68, longitude: 12.57 },
  "Europe/Helsinki": { latitude: 60.17, longitude: 24.94 },
  "Europe/Athens": { latitude: 37.98, longitude: 23.73 },
  "Europe/Istanbul": { latitude: 41.01, longitude: 28.98 },
  "Europe/Moscow": { latitude: 55.76, longitude: 37.62 },
  "Europe/Kyiv": { latitude: 50.45, longitude: 30.52 },
  "Atlantic/Reykjavik": { latitude: 64.15, longitude: -21.94 },
  "America/New_York": { latitude: 40.71, longitude: -74.01 },
  "America/Detroit": { latitude: 42.33, longitude: -83.05 },
  "America/Indiana/Indianapolis": { latitude: 39.77, longitude: -86.16 },
  "America/Toronto": { latitude: 43.65, longitude: -79.38 },
  "America/Halifax": { latitude: 44.65, longitude: -63.57 },
  "America/Chicago": { latitude: 41.88, longitude: -87.63 },
  "America/Winnipeg": { latitude: 49.9, longitude: -97.14 },
  "America/Denver": { latitude: 39.74, longitude: -104.99 },
  "America/Edmonton": { latitude: 53.55, longitude: -113.49 },
  "America/Phoenix": { latitude: 33.45, longitude: -112.07 },
  "America/Los_Angeles": { latitude: 34.05, longitude: -118.24 },
  "America/Vancouver": { latitude: 49.28, longitude: -123.12 },
  "America/Anchorage": { latitude: 61.22, longitude: -149.9 },
  "Pacific/Honolulu": { latitude: 21.31, longitude: -157.86 },
  "America/Mexico_City": { latitude: 19.43, longitude: -99.13 },
  "America/Bogota": { latitude: 4.71, longitude: -74.07 },
  "America/Lima": { latitude: -12.05, longitude: -77.04 },
  "America/Santiago": { latitude: -33.45, longitude: -70.67 },
  "America/Sao_Paulo": { latitude: -23.55, longitude: -46.63 },
  "America/Argentina/Buenos_Aires": { latitude: -34.6, longitude: -58.38 },
  "America/Kentucky/Louisville": { latitude: 38.25, longitude: -85.76 },
  "US/Eastern": { latitude: 40.71, longitude: -74.01 },
  "US/Central": { latitude: 41.88, longitude: -87.63 },
  "US/Mountain": { latitude: 39.74, longitude: -104.99 },
  "US/Pacific": { latitude: 34.05, longitude: -118.24 },
  "Asia/Dubai": { latitude: 25.2, longitude: 55.27 },
  "Asia/Jerusalem": { latitude: 31.77, longitude: 35.21 },
  "Asia/Riyadh": { latitude: 24.71, longitude: 46.68 },
  "Asia/Tehran": { latitude: 35.69, longitude: 51.39 },
  "Asia/Baghdad": { latitude: 33.32, longitude: 44.37 },
  "Asia/Karachi": { latitude: 24.86, longitude: 67.01 },
  "Asia/Kolkata": { latitude: 22.57, longitude: 88.36 },
  "Asia/Dhaka": { latitude: 23.81, longitude: 90.41 },
  "Asia/Bangkok": { latitude: 13.76, longitude: 100.5 },
  "Asia/Jakarta": { latitude: -6.21, longitude: 106.85 },
  "Asia/Ho_Chi_Minh": { latitude: 10.82, longitude: 106.63 },
  "Asia/Singapore": { latitude: 1.35, longitude: 103.82 },
  "Asia/Kuala_Lumpur": { latitude: 3.14, longitude: 101.69 },
  "Asia/Manila": { latitude: 14.6, longitude: 120.98 },
  "Asia/Hong_Kong": { latitude: 22.32, longitude: 114.17 },
  "Asia/Shanghai": { latitude: 31.23, longitude: 121.47 },
  "Asia/Taipei": { latitude: 25.03, longitude: 121.57 },
  "Asia/Tokyo": { latitude: 35.68, longitude: 139.69 },
  "Asia/Seoul": { latitude: 37.57, longitude: 126.98 },
  "Australia/Perth": { latitude: -31.95, longitude: 115.86 },
  "Australia/Brisbane": { latitude: -27.47, longitude: 153.03 },
  "Australia/Sydney": { latitude: -33.87, longitude: 151.21 },
  "Australia/Melbourne": { latitude: -37.81, longitude: 144.96 },
  "Pacific/Auckland": { latitude: -36.85, longitude: 174.76 },
  "Pacific/Fiji": { latitude: -18.14, longitude: 178.44 },
  "Pacific/Guam": { latitude: 13.44, longitude: 144.79 },
  "Africa/Cairo": { latitude: 30.04, longitude: 31.24 },
  "Africa/Johannesburg": { latitude: -26.2, longitude: 28.05 },
  "Africa/Lagos": { latitude: 6.52, longitude: 3.38 },
  "Africa/Nairobi": { latitude: -1.29, longitude: 36.82 },
  "Africa/Casablanca": { latitude: 33.57, longitude: -7.59 },
};

/** City for this computer's time zone. Null when that zone is not in the bundled list. */
export function homeFromZone(zone: string | null | undefined): HomePoint | null {
  if (!zone) return null;
  return CITIES[zone] ?? null;
}

export function homePoint(): HomePoint | null {
  let zone: string | undefined;
  try {
    zone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  } catch {
    return null;
  }
  return homeFromZone(zone);
}
