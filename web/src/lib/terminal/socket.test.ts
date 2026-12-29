import { describe, expect, it } from 'vitest';
import { terminalUrl } from './socket.ts';

describe('terminalUrl', () => {
  it('follows the scheme of the page and escapes the names', () => {
    const target = { server: 's', engine: 'docker', name: 'a/../b' };
    const size = { rows: 24, cols: 80 };
    expect(terminalUrl('https://panel.example', target, size)).toBe(
      'wss://panel.example/v1/servers/s/containers/docker/a%2F..%2Fb/terminal?rows=24&cols=80',
    );
    expect(terminalUrl('http://localhost:8', target, size)).toMatch(/^ws:\/\/localhost:8\//);
  });
});
