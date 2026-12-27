/**
 * The panel's CSP allows no `<style>` with text in it, and xterm makes three.
 * While it opens, it is given stand-ins that keep their rules in constructed
 * style sheets, which the CSP allows.
 */
export function withAdoptedStyles(doc: Document, open: () => void): () => void {
  const sheets: CSSStyleSheet[] = [];
  const create = doc.createElement;

  function standIn(): HTMLElement {
    const element = create.call(doc, 'template');
    const sheet = new CSSStyleSheet();
    sheets.push(sheet);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sheet];
    Object.defineProperty(element, 'textContent', {
      set: (rules: string) => sheet.replaceSync(rules),
    });
    return element;
  }

  doc.createElement = ((tag: string, options?: ElementCreationOptions) =>
    tag === 'style' ? standIn() : create.call(doc, tag, options)) as Document['createElement'];
  try {
    open();
  } finally {
    doc.createElement = create;
  }

  return () => {
    doc.adoptedStyleSheets = doc.adoptedStyleSheets.filter((sheet) => !sheets.includes(sheet));
  };
}
