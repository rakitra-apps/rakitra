/** The app whose pages are shown, read once by their layout. */
import { getContext, setContext } from 'svelte';
import type { components } from './api/schema.d.ts';

type AppInfo = components['schemas']['AppInfo'];

export interface AppContext {
  /** The app; the layout draws its pages only once it is here. */
  readonly app: AppInfo;
  set(app: AppInfo): void;
}

const KEY = Symbol('app');

export function provideApp(context: AppContext): void {
  setContext(KEY, context);
}

export function useApp(): AppContext {
  return getContext(KEY);
}
