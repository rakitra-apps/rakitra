import { describe, expect, it, vi } from 'vitest';
import { cpuShare, formatBytes } from './format.ts';
import { appRequest, type AppForm } from './newApp.ts';
import { poll } from './poll.ts';

const form: AppForm = {
  name: ' web ',
  server: '',
  type: 'native',
  engine: 'podman',
  image: 'docker.io/library/nginx:1.27',
  port: '80',
  memory: ' ',
  cpu: '',
};

describe('appRequest', () => {
  it('sends only what was filled in', () => {
    expect(appRequest(form)).toEqual({ name: 'web' });
    expect(appRequest({ ...form, server: 's2', memory: '256M', cpu: '50%' })).toEqual({
      name: 'web',
      server_id: 's2',
      memory: '256M',
      cpu: '50%',
    });
  });

  it('describes each kind of container', () => {
    expect(appRequest({ ...form, type: 'image' }).container).toEqual({
      port: 80,
      image: 'docker.io/library/nginx:1.27',
      engine: 'podman',
    });
    expect(appRequest({ ...form, type: 'dockerfile' }).container).toEqual({
      port: 80,
      engine: 'podman',
    });
    expect(appRequest({ ...form, type: 'compose', engine: 'docker' }).container).toEqual({
      port: 80,
      compose: true,
    });
  });
});

describe('usage', () => {
  it('needs two samples and survives a restarted counter', () => {
    const first = { cpu_usec: 1_000_000, sampled_at_unix_ms: 1000 };
    expect(cpuShare(undefined, first)).toBeNull();
    expect(cpuShare(first, { cpu_usec: 2_000_000, sampled_at_unix_ms: 3000 })).toBe(0.5);
    expect(cpuShare(first, { cpu_usec: 0, sampled_at_unix_ms: 3000 })).toBeNull();
    expect(cpuShare(first, first)).toBeNull();
  });

  it('writes bytes in the largest unit that fits', () => {
    expect(formatBytes(0)).toContain('0');
    expect(formatBytes(1536)).toContain('1.5');
    expect(formatBytes(3 * 1024 ** 5)).toContain('3,072');
  });
});

describe('poll', () => {
  it('goes on after a failure and stops when asked', async () => {
    vi.useFakeTimers();
    const work = vi.fn().mockRejectedValue(new Error('offline'));
    const stop = poll(1000, work);
    await vi.advanceTimersByTimeAsync(2000);
    expect(work).toHaveBeenCalledTimes(3);
    stop();
    await vi.advanceTimersByTimeAsync(5000);
    expect(work).toHaveBeenCalledTimes(3);
    vi.useRealTimers();
  });
});
