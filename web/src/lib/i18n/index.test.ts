import { describe, expect, it } from 'vitest';
import { t } from '.';

describe('t', () => {
  it('returns the text of a key', () => {
    expect(t('app.name')).toBe('Rakitra');
  });

  it('fills in a value', () => {
    expect(t('app.version', { version: '1.2.3' })).toBe('Version 1.2.3');
  });

  it('keeps a placeholder that has no value', () => {
    expect(t('app.version')).toBe('Version {version}');
    expect(t('app.version', { other: 1 })).toBe('Version {version}');
  });

  it('does not expand what a value holds', () => {
    expect(t('app.version', { version: '{version}' })).toBe('Version {version}');
  });
});
