/** The servers and projects, and the ones the pickers have chosen. */
import { api } from './api/client.ts';
import { settle } from './api/errors.ts';
import type { components } from './api/schema';

type Server = components['schemas']['ServerInfo'];
type Project = components['schemas']['ProjectInfo'];

function remembered(key: string): string {
  try {
    return localStorage.getItem(key) ?? '';
  } catch {
    return '';
  }
}

function remember(key: string, value: string): void {
  try {
    localStorage.setItem(key, value);
  } catch {
    // Storage may be turned off; the choice then lasts as long as the page.
  }
}

class Places {
  servers = $state<Server[]>([]);
  projects = $state<Project[]>([]);
  /** The chosen ids; empty means all of them. */
  serverId = $state(remembered('server'));
  projectId = $state(remembered('project'));
  error = $state<string | null>(null);

  async load(): Promise<void> {
    const [servers, projects] = await Promise.all([
      settle(api.GET('/v1/servers')),
      settle(api.GET('/v1/projects')),
    ]);
    this.error = servers.error ?? projects.error;
    if (servers.data) {
      this.servers = servers.data.servers;
      // A server or project that is gone is no longer chosen.
      if (!this.servers.some((s) => s.id === this.serverId)) this.chooseServer('');
    }
    if (projects.data) {
      this.projects = projects.data.projects;
      if (!this.projects.some((p) => p.id === this.projectId)) this.chooseProject('');
    }
  }

  chooseServer(id: string): void {
    this.serverId = id;
    remember('server', id);
  }

  chooseProject(id: string): void {
    this.projectId = id;
    remember('project', id);
  }
}

export const places = new Places();
