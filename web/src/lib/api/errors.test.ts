import { describe, expect, it } from 'vitest';
import { t } from '../i18n/index.ts';
import { errorText } from './errors.ts';

const body = (code: string, message: string) => ({ error: { code, message } });

describe('errorText', () => {
  it('words the codes a person meets, and otherwise says what the server said', () => {
    expect(errorText(body('sign_in_failed', 'x'))).toBe(t('error.signInFailed'));
    expect(errorText(body('too_many_requests', 'x'))).toBe(t('error.tooManyRequests'));
    expect(errorText(body('conflict', 'taken'))).toBe('taken');
    expect(errorText(body('conflict', ''))).toBe(t('error.unknown'));
    expect(errorText('<html>')).toBe(t('error.unreachable'));
  });
});
