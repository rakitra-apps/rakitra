import { defineConfig, devices } from '@playwright/test';

// The built pages under `vite preview`; the tests answer /v1 themselves.
export default defineConfig({
  testDir: 'tests',
  forbidOnly: true,
  retries: 0,
  use: { baseURL: 'http://127.0.0.1:4173' },
  // Light and dark, desktop and mobile (docs/dev/testing.md).
  projects: (['light', 'dark'] as const).flatMap((colorScheme) => [
    { name: `desktop-${colorScheme}`, use: { ...devices['Desktop Chrome'], colorScheme } },
    { name: `mobile-${colorScheme}`, use: { ...devices['Pixel 7'], colorScheme } },
  ]),
  webServer: {
    command: 'pnpm build && pnpm vite preview --host 127.0.0.1 --port 4173 --strictPort',
    url: 'http://127.0.0.1:4173',
  },
});
