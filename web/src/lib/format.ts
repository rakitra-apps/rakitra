/** Numbers and dates, written for the browser's locale. */
const dateTime = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' });

export function formatTime(unixMs: number): string {
  return dateTime.format(unixMs);
}
