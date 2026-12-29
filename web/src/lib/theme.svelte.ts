/** The chosen theme; `static/theme.js` applies it before the first paint. */
export type Choice = 'system' | 'light' | 'dark';

function saved(): Choice {
  try {
    const value = localStorage.getItem('theme');
    return value === 'light' || value === 'dark' ? value : 'system';
  } catch {
    return 'system';
  }
}

class Theme {
  choice = $state<Choice>(saved());

  set(choice: Choice): void {
    this.choice = choice;
    try {
      if (choice === 'system') localStorage.removeItem('theme');
      else localStorage.setItem('theme', choice);
    } catch {
      // Storage may be turned off; the choice then lasts as long as the page.
    }
    const dark =
      choice === 'dark' ||
      (choice === 'system' && globalThis.matchMedia?.('(prefers-color-scheme: dark)').matches);
    document.documentElement.classList.toggle('dark', dark === true);
  }
}

export const theme = new Theme();
