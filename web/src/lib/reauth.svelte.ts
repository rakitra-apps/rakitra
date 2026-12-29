/**
 * Sudo mode (ADR 0009): a change the server refuses with `reauth_required`
 * asks for the password again, and is then sent once more.
 */
import { errorCode } from './api/errors.ts';

class Reauthentication {
  open = $state(false);
  #waiting: ((done: boolean) => void)[] = [];

  /** Resolves with whether the password was given. */
  request(): Promise<boolean> {
    this.open = true;
    return new Promise((resolve) => this.#waiting.push(resolve));
  }

  finish(done: boolean): void {
    this.open = false;
    for (const resolve of this.#waiting.splice(0)) resolve(done);
  }
}

export const reauth = new Reauthentication();

export async function sudo<R extends { error?: unknown }>(call: () => Promise<R>): Promise<R> {
  const answer = await call();
  if (errorCode(answer.error) !== 'reauth_required') return answer;
  return (await reauth.request()) ? call() : answer;
}
