/** Lines of logs, from the pieces the API sends them in. */
import type { components } from './api/schema.d.ts';

/** The most lines a page keeps; older ones are dropped. */
export const MAX_LINES = 2000;

export function keepLast(lines: string[]): string[] {
  return lines.length > MAX_LINES ? lines.slice(-MAX_LINES) : lines;
}

export function logLine(entry: components['schemas']['LogEntryInfo']): string {
  const time = new Date(entry.time_unix_us / 1000).toISOString();
  return `${time} ${entry.port} ${entry.message}`;
}

/**
 * Joins a chunk of a build log to what came before. A chunk can end in the
 * middle of a line, which the next one goes on with.
 */
export function appendChunk(lines: string[], text: string): string[] {
  if (!text) return lines;
  const open = lines.at(-1) ?? '';
  return keepLast([...lines.slice(0, -1), ...(open + text).split('\n')]);
}
