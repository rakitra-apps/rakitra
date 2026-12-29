/** The containers of a server: what the pages of the Docker and Podman views share. */
import type { components } from './api/schema.d.ts';

export type Engine = 'docker' | 'podman';

export type Entry = components['schemas']['InventoryEntry'];

export type NewContainer = components['schemas']['NewServerContainer'];

export type Port = components['schemas']['NewContainerPort'];

/** A line of a form field that could not be read. */
export class InvalidLine extends Error {
  constructor(readonly line: string) {
    super(line);
  }
}

export function lines(text: string): string[] {
  return text
    .split('\n')
    .map((line) => line.trim())
    .filter((line) => line !== '');
}

export function words(text: string): string[] {
  return text.split(/[\s,]+/).filter((word) => word !== '');
}

/** `[address:]host:container[/protocol]`. The server judges the values. */
export function port(line: string): Port {
  const found = /^(?:(.+):)?(\d{1,5}):(\d{1,5})(?:\/(tcp|udp))?$/.exec(line);
  const [, address, host, container, protocol] = found ?? [];
  if (!host || !container) throw new InvalidLine(line);
  return {
    host: Number(host),
    container: Number(container),
    ...(address ? { address } : {}),
    ...(protocol ? { protocol } : {}),
  };
}

export function envPair(line: string): { name: string; value: string } {
  const at = line.indexOf('=');
  if (at < 1) throw new InvalidLine(line);
  return { name: line.slice(0, at), value: line.slice(at + 1) };
}

/** `source:/target[:ro]`. */
export function volume(line: string): { source: string; target: string; read_only: boolean } {
  const parts = line.split(':');
  const read_only = parts.length === 3 && parts[2] === 'ro';
  const [source, target] = parts;
  if (!source || !target || (parts.length !== 2 && !read_only)) throw new InvalidLine(line);
  return { source, target, read_only };
}
