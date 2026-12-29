/** Numbers and dates, written for the browser's locale. */
const dateTime = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' });

export function formatTime(unixMs: number): string {
  return dateTime.format(unixMs);
}

const units = ['byte', 'kilobyte', 'megabyte', 'gigabyte', 'terabyte'] as const;

export function formatBytes(bytes: number): string {
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return new Intl.NumberFormat(undefined, {
    style: 'unit',
    unit: units[unit],
    maximumFractionDigits: 1,
  }).format(value);
}

export function formatPercent(fraction: number): string {
  return new Intl.NumberFormat(undefined, {
    style: 'percent',
    maximumFractionDigits: 1,
  }).format(fraction);
}

/** One CPU's worth of time is 100 %; `null` until there are two samples. */
export function cpuShare(
  before: { cpu_usec: number; sampled_at_unix_ms: number } | undefined,
  now: { cpu_usec: number; sampled_at_unix_ms: number },
): number | null {
  if (!before) return null;
  const elapsed = (now.sampled_at_unix_ms - before.sampled_at_unix_ms) * 1000;
  const used = now.cpu_usec - before.cpu_usec;
  // A restarted app counts from zero again.
  return elapsed > 0 && used >= 0 ? used / elapsed : null;
}
