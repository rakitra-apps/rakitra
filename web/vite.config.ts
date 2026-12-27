import adapter from '@sveltejs/adapter-static';
import { sveltekit } from '@sveltejs/kit/vite';
import { vitePreprocess } from '@sveltejs/vite-plugin-svelte';
import tailwindcss from '@tailwindcss/vite';
import { svelteTesting } from '@testing-library/svelte/vite';
import { defineConfig } from 'vitest/config';

export default defineConfig({
  plugins: [
    tailwindcss(),
    sveltekit({
      preprocess: vitePreprocess(),
      // A single page app: rakitrad serves index.html for every page.
      adapter: adapter({ fallback: 'index.html', precompress: true }),
      // ADR 0054. SvelteKit adds the hash of its start script; rakitrad sends
      // this policy as a header too, with `frame-ancestors`.
      csp: {
        mode: 'hash',
        directives: {
          'default-src': ['self'],
          'script-src': ['self'],
          'style-src': ['self'],
          'img-src': ['self', 'data:'],
          'font-src': ['self'],
          'connect-src': ['self'],
          'object-src': ['none'],
          'base-uri': ['none'],
          'form-action': ['self'],
        },
      },
    }),
    svelteTesting(),
  ],
  // Nothing inlined: the policy allows fonts and images from the panel only.
  build: { assetsInlineLimit: 0 },
  server: {
    // `pnpm dev` talks to a rakitrad reached through an SSH tunnel.
    proxy: { '/v1': { target: 'http://127.0.0.1:8080', ws: true } },
    fs: { allow: ['../design/brand'] },
  },
  test: {
    environment: 'jsdom',
    include: ['src/**/*.test.ts'],
    coverage: {
      include: ['src/lib/**'],
      exclude: ['src/lib/api/schema.d.ts'],
      thresholds: { lines: 95, functions: 95, branches: 95, statements: 95 },
    },
  },
});
