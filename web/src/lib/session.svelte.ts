/** Who is signed in. The cookie is the browser's; only its CSRF token is here. */
import { api, setCsrfToken, setUnauthorized } from './api/client.ts';
import { errorCode, errorText } from './api/errors.ts';
import type { components } from './api/schema';
import { t } from './i18n/index.ts';
import { usePasskey } from './passkey.ts';

type Info = components['schemas']['SessionInfo'];
export type SecondFactor = components['schemas']['SecondFactor'];

export type SignInOutcome =
  { kind: 'signed_in' } | { kind: 'second_factor' } | { kind: 'failed'; message: string };

class Session {
  status = $state<'loading' | 'signed_in' | 'signed_out' | 'unreachable'>('loading');
  current = $state<Info | null>(null);

  /** Asks the server whether the browser's cookie still holds a session. */
  async load(): Promise<void> {
    this.status = 'loading';
    try {
      const { data, response } = await api.GET('/v1/session');
      if (data) {
        this.#signedIn(data.session, data.csrf_token);
      } else if (response.status === 401) {
        this.clear();
      } else {
        this.status = 'unreachable';
      }
    } catch {
      this.status = 'unreachable';
    }
  }

  async signIn(username: string, password: string, second?: SecondFactor): Promise<SignInOutcome> {
    try {
      const { data, error } = await api.POST('/v1/session', {
        body: {
          username,
          password,
          transport: 'cookie',
          ...(second ? { second_factor: second } : {}),
        },
      });
      if (data) {
        this.#signedIn(data.session, data.csrf_token);
        return { kind: 'signed_in' };
      }
      if (errorCode(error) === 'second_factor_required') return { kind: 'second_factor' };
      return { kind: 'failed', message: errorText(error) };
    } catch {
      return { kind: 'failed', message: t('error.unreachable') };
    }
  }

  /**
   * Proves the password again, for the changes that need it. The server
   * replaces the session's token, so the CSRF token changes too.
   * Returns why it failed, or `null`.
   */
  async reauth(password: string, second?: SecondFactor): Promise<string | null> {
    try {
      const { data, error } = await api.POST('/v1/session/reauth', {
        body: { password, ...(second ? { second_factor: second } : {}) },
      });
      if (!data) return errorText(error);
      this.#signedIn(data.session, data.csrf_token);
      return null;
    } catch {
      return t('error.unreachable');
    }
  }

  /**
   * Signs in with a passkey alone, which names its user. Returns why it
   * failed, or `null`.
   */
  async signInWithPasskey(): Promise<string | null> {
    try {
      const answered = await this.#answerChallenge();
      if ('error' in answered) return answered.error;
      const { data, error } = await api.POST('/v1/session/passkey', {
        body: { ...answered, transport: 'cookie' },
      });
      if (!data) return errorText(error);
      this.#signedIn(data.session, data.csrf_token);
      return null;
    } catch {
      return t('error.unreachable');
    }
  }

  /** Signs in with the password and a passkey as the second factor. */
  async signInWithPasswordAndPasskey(username: string, password: string): Promise<SignInOutcome> {
    try {
      const answered = await this.#answerChallenge();
      if ('error' in answered) return { kind: 'failed', message: answered.error };
      return await this.signIn(username, password, { passkey: answered });
    } catch {
      return { kind: 'failed', message: t('error.unreachable') };
    }
  }

  /** Opens sudo mode with a passkey. Returns why it failed, or `null`. */
  async reauthWithPasskey(): Promise<string | null> {
    try {
      const answered = await this.#answerChallenge();
      if ('error' in answered) return answered.error;
      const { data, error } = await api.POST('/v1/session/reauth/passkey', { body: answered });
      if (!data) return errorText(error);
      this.#signedIn(data.session, data.csrf_token);
      return null;
    } catch {
      return t('error.unreachable');
    }
  }

  async #answerChallenge() {
    const { data, error } = await api.POST('/v1/session/passkey-challenge');
    if (!data) return { error: errorText(error) };
    const credential = await usePasskey(data.options);
    if (!credential) return { error: t('passkey.stopped') };
    return { ceremony: data.ceremony, credential };
  }

  async signOut(): Promise<void> {
    try {
      await api.DELETE('/v1/session');
    } finally {
      this.clear();
    }
  }

  /** Forgets the session, after a sign-out or an answer that it has ended. */
  clear(): void {
    setCsrfToken(null);
    this.current = null;
    this.status = 'signed_out';
  }

  #signedIn(info: Info, csrf: string | null | undefined): void {
    setCsrfToken(csrf ?? null);
    this.current = info;
    this.status = 'signed_in';
  }
}

export const session = new Session();

setUnauthorized(() => {
  if (session.status === 'signed_in') session.clear();
});
