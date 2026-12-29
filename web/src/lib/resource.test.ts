import { describe, expect, it, vi } from 'vitest';
import { certificateStatus } from './certificate.ts';
import { Resource } from './resource.svelte.ts';

describe('Resource', () => {
  it('reads again after a change and keeps the failure of a refused one', async () => {
    const read = vi.fn().mockResolvedValue({ data: 1 });
    const resource = new Resource<number>(read);
    await resource.load();
    expect(resource.data).toBe(1);

    const done = vi.fn();
    expect(await resource.change(async () => ({ data: 'made' }), done)).toBe(true);
    expect(done).toHaveBeenCalledWith('made');
    expect(read).toHaveBeenCalledTimes(2);

    const refused = { error: { error: { code: 'conflict', message: 'taken' } } };
    expect(await resource.change(async () => refused)).toBe(false);
    expect(resource.error).toBe('taken');
    expect(resource.busy).toBe(false);
    expect(read).toHaveBeenCalledTimes(2);
  });
});

describe('certificateStatus', () => {
  it('maps each state to a status', () => {
    expect(certificateStatus('valid')).toBe('online');
    expect(certificateStatus('expiring')).toBe('warning');
    expect(certificateStatus('needs_dns01')).toBe('warning');
    expect(certificateStatus('expired')).toBe('offline');
    expect(certificateStatus('none')).toBe('info');
    expect(certificateStatus('disabled')).toBe('info');
  });
});
