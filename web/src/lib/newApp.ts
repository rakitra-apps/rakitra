/** The request that creates an app, from what the form holds. */
import type { components } from './api/schema.d.ts';

export type AppType = 'native' | 'image' | 'dockerfile' | 'compose';

export interface AppForm {
  name: string;
  server: string;
  type: AppType;
  engine: string;
  image: string;
  port: string;
  memory: string;
  cpu: string;
}

export function appRequest(form: AppForm): components['schemas']['NewAppRequest'] {
  const request: components['schemas']['NewAppRequest'] = { name: form.name.trim() };
  if (form.server) request.server_id = form.server;
  if (form.memory.trim()) request.memory = form.memory.trim();
  if (form.cpu.trim()) request.cpu = form.cpu.trim();
  if (form.type !== 'native') {
    request.container = {
      port: Number(form.port),
      ...(form.type === 'image' ? { image: form.image.trim() } : {}),
      // Compose runs on Podman only.
      ...(form.type === 'compose' ? { compose: true } : { engine: form.engine }),
    };
  }
  return request;
}
