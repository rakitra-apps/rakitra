import { describe, expect, it } from 'vitest';
import { InvalidLine, envPair, lines, port, volume, words } from './engine.ts';

describe('the lines of the container form', () => {
  it('reads ports with and without an address and a protocol', () => {
    expect(port('8080:80')).toEqual({ host: 8080, container: 80 });
    expect(port('127.0.0.1:53:53/udp')).toEqual({
      address: '127.0.0.1',
      host: 53,
      container: 53,
      protocol: 'udp',
    });
    for (const bad of ['80', 'a:80', '80:80/sctp', '123456:80', '']) {
      expect(() => port(bad)).toThrow(InvalidLine);
    }
  });

  it('keeps everything after the first = as the value', () => {
    expect(envPair('A=b=c')).toEqual({ name: 'A', value: 'b=c' });
    expect(envPair('A=')).toEqual({ name: 'A', value: '' });
    for (const bad of ['A', '=b']) expect(() => envPair(bad)).toThrow(InvalidLine);
  });

  it('reads volumes', () => {
    expect(volume('data:/var/lib')).toEqual({
      source: 'data',
      target: '/var/lib',
      read_only: false,
    });
    expect(volume('data:/var/lib:ro').read_only).toBe(true);
    for (const bad of ['data', 'data:', 'a:b:rw', 'a:b:ro:x']) {
      expect(() => volume(bad)).toThrow(InvalidLine);
    }
  });

  it('drops empty lines and words', () => {
    expect(lines(' a \n\n b ')).toEqual(['a', 'b']);
    expect(words(' a, b  c ')).toEqual(['a', 'b', 'c']);
  });
});
