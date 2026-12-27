import { t } from '../i18n/index.ts';
import type { components } from './schema';

export type ErrorBody = components['schemas']['ErrorBody'];
export type ErrorCode = components['schemas']['ErrorCode'];

export function errorCode(error: unknown): ErrorCode | null {
  return (error as ErrorBody | undefined)?.error?.code ?? null;
}

/** The text to show for a failed request. */
export function errorText(error: unknown): string {
  switch (errorCode(error)) {
    case 'sign_in_failed':
      return t('error.signInFailed');
    case 'too_many_requests':
      return t('error.tooManyRequests');
    case null:
      return t('error.unreachable');
    default:
      return (error as ErrorBody).error.message || t('error.unknown');
  }
}

/**
 * The outcome of a call: its data, or the text that says why there is none.
 * A request that never got an answer is an error like any other.
 */
export async function settle<T>(
  call: Promise<{ data?: T; error?: unknown }>,
): Promise<{ data: T | undefined; error: string | null }> {
  try {
    const answer = await call;
    return {
      data: answer.data,
      error: answer.error === undefined ? null : errorText(answer.error),
    };
  } catch {
    return { data: undefined, error: t('error.unreachable') };
  }
}
