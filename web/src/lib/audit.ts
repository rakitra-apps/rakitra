/** The newest part of the audit log, which the API gives oldest first. */
import { api } from './api/client.ts';
import type { components } from './api/schema.d.ts';

export type AuditEvent = components['schemas']['AuditEventInfo'];

/** How many events the page keeps. */
export const MAX_EVENTS = 500;

const PAGE = 1000;

export interface Tail {
  /** Newest last, at most `MAX_EVENTS`. */
  events: AuditEvent[];
  /** Whether older events were left out. */
  cut: boolean;
}

export async function readTail(): Promise<{ data?: Tail; error?: unknown }> {
  const tail: Tail = { events: [], cut: false };
  let after = 0;
  for (;;) {
    const answer = await api.GET('/v1/audit', { params: { query: { after, limit: PAGE } } });
    if (!answer.data) return { error: answer.error };
    const page = answer.data.events;
    const all = [...tail.events, ...page];
    tail.cut ||= all.length > MAX_EVENTS;
    tail.events = all.slice(-MAX_EVENTS);
    const last = page.at(-1);
    // A short page is the end of the log.
    if (!last || page.length < PAGE) return { data: tail };
    after = last.seq;
  }
}
