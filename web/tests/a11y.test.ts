import AxeBuilder from '@axe-core/playwright';
import { expect, test } from '@playwright/test';
import { serve, signedOut } from './mock';

for (const [path, heading] of [
  ['/', 'Overview'],
  ['/account', 'Account'],
  ['/dns-providers', 'DNS providers'],
  ['/containers', 'Containers'],
  ['/services', 'Services'],
  ['/servers', 'Servers'],
  ['/audit', 'Audit log'],
  ['/settings', 'Settings'],
  ['/projects', 'Projects'],
  ['/databases', 'Databases'],
  ['/backups', 'Backups'],
] as const) {
  test(`${path} has no accessibility violation`, async ({ page }) => {
    await serve(page);
    await page.goto(path);
    await expect(page.getByRole('heading', { level: 1, name: heading })).toBeVisible();
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
  });
}

test('the sign-in form has no accessibility violation', async ({ page }) => {
  await signedOut(page);
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'Sign in' })).toBeVisible();
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});

// SvelteKit writes a `style` attribute on its route announcer. The policy refuses
// it and `app.css` gives the element the same styles, so this one report is known.
const announcerStyle = 'sha256-S8qMpvofolR8Mpjy4kQvEm7m1q8clzU4dfDH0AmvZjo=';

test('the content security policy blocks nothing the page needs', async ({ page }) => {
  const blocked: string[] = [];
  page.on('console', (message) => {
    const text = message.text();
    if (text.includes('Content Security Policy') && !text.includes(announcerStyle)) {
      blocked.push(text);
    }
  });
  await serve(page);
  await page.goto('/');
  await expect(page.getByRole('heading', { level: 1, name: 'Overview' })).toBeVisible();
  await expect(page.locator('#svelte-announcer')).toHaveCSS('clip-path', 'inset(50%)');
  expect(blocked).toEqual([]);
});

test('the command palette opens with the keyboard and goes to a page', async ({ page }) => {
  await serve(page);
  await page.goto('/');
  await expect(page.getByRole('heading', { level: 1, name: 'Overview' })).toBeVisible();
  await page.keyboard.press('Control+k');
  await page.getByLabel('Type a command').fill('account');
  await page.keyboard.press('Enter');
  await expect(page.getByRole('heading', { level: 1, name: 'Account' })).toBeVisible();
});
