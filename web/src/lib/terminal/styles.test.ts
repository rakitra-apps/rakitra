import { describe, expect, it } from 'vitest';
import { withAdoptedStyles } from './styles.ts';

/** Only what `withAdoptedStyles` touches. */
function fakeDocument() {
  return {
    adoptedStyleSheets: [] as unknown[],
    createElement: (tag: string) => ({ tag }) as Record<string, unknown>,
  };
}

describe('withAdoptedStyles', () => {
  it('gives stand-ins for style elements only while opening, and drops their sheets', () => {
    const rules: string[] = [];
    globalThis.CSSStyleSheet = class {
      replaceSync(text: string) {
        rules.push(text);
      }
    } as unknown as typeof CSSStyleSheet;
    const doc = fakeDocument();
    const create = doc.createElement;

    const dispose = withAdoptedStyles(doc as unknown as Document, () => {
      const style = doc.createElement('style');
      expect(style['tag']).toBe('template');
      style['textContent'] = 'a {}';
      expect(doc.createElement('div')['tag']).toBe('div');
    });

    expect(rules).toEqual(['a {}']);
    expect(doc.createElement).toBe(create);
    expect(doc.adoptedStyleSheets).toHaveLength(1);
    dispose();
    expect(doc.adoptedStyleSheets).toHaveLength(0);
  });
});
