import { describe, expect, it } from 'vitest';
import { appendChunk, keepLast, logLine, MAX_LINES } from './logs.ts';

describe('appendChunk', () => {
  it('goes on with a line cut between two chunks', () => {
    const first = appendChunk([], 'compiling ma');
    expect(appendChunk(first, 'in\ndone\n')).toEqual(['compiling main', 'done', '']);
    expect(appendChunk(first, '')).toBe(first);
  });

  it('keeps only the last lines', () => {
    const lines = keepLast(Array.from({ length: MAX_LINES + 5 }, (_, i) => String(i)));
    expect(lines).toHaveLength(MAX_LINES);
    expect(lines[0]).toBe('5');
  });
});

describe('logLine', () => {
  it('writes the time, the instance and the message as text', () => {
    expect(
      logLine({ time_unix_us: 1_000_000, port: 3000, priority: null, message: '<b>hi</b>' }),
    ).toBe('1970-01-01T00:00:01.000Z 3000 <b>hi</b>');
  });
});
