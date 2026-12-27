import AxeBuilder from '@axe-core/playwright';
import { expect, test } from '@playwright/test';

test('the start page has no accessibility violation', async ({ page }) => {
  await page.route('**/v1/**', (route) => route.fulfill({ json: { version: '0.0.0' } }));
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'Rakitra' })).toBeVisible();
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});

test('the content security policy blocks nothing the page needs', async ({ page }) => {
  const blocked: string[] = [];
  page.on('console', (message) => {
    if (message.text().includes('Content Security Policy')) blocked.push(message.text());
  });
  await page.route('**/v1/**', (route) => route.fulfill({ json: { version: '0.0.0' } }));
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'Rakitra' })).toBeVisible();
  expect(blocked).toEqual([]);
});
