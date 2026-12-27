/**
 * What a page reads from the API and the changes it makes to it: the data,
 * why the last call failed, and a change that reads the data again.
 */
import { settle } from './api/errors.ts';
import { sudo } from './reauth.svelte.ts';

type Call<T> = () => Promise<{ data?: T | undefined; error?: unknown }>;

export class Resource<T> {
  data = $state<T | undefined>();
  error = $state<string | null>(null);
  busy = $state(false);
  readonly #read: Call<T>;

  constructor(read: Call<T>) {
    this.#read = read;
  }

  load = async (): Promise<void> => {
    const answer = await settle(this.#read());
    this.error = answer.error;
    this.data = answer.data;
  };

  /** Makes a change, then reads again. Says whether the change was made. */
  change = async <R>(call: Call<R>, done?: (data: R) => void): Promise<boolean> => {
    this.busy = true;
    const answer = await settle(sudo(call));
    this.busy = false;
    if (answer.error !== null) {
      this.error = answer.error;
      return false;
    }
    if (answer.data !== undefined) done?.(answer.data);
    await this.load();
    return true;
  };
}
