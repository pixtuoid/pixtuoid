import { defineConfig, devices } from '@playwright/test';

// Runs against the PRODUCTION build via `astro preview` — the dev server's Vite
// cache has twice masqueraded as a site bug in this repo. `dist/` must exist:
// `just site-e2e` builds first, and in CI the build step precedes the e2e step.
export default defineConfig({
  testDir: './tests/e2e',
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 1 : 0,
  reporter: process.env.CI ? 'github' : 'list',
  timeout: 45_000,
  use: {
    baseURL: 'http://localhost:4321/',
    trace: 'on-first-retry',
  },
  projects: [
    // Chromium only: it's the browser CI already installs, and the suite gates
    // cross-component CONTRACTS, not engine differences.
    { name: 'chromium', use: { ...devices['Desktop Chrome'] } },
  ],
  webServer: {
    // reuse stays false: a squatted port must fail loud, never quietly test old
    // bytes. Readiness stays Playwright's URL poll because Astro's /_astro/status
    // health endpoint is a `configureServer` middleware
    // (https://github.com/withastro/astro/blob/astro@7.4.12/packages/astro/src/vite-plugin-dev-status/index.ts#L6-L8),
    // a hook Vite runs on its dev server alone
    // (https://v8.vite.dev/guide/api-plugin.html#configureserver); `astro preview` 404s it.
    // Under an agent astro daemonizes `preview`, which Playwright reads as an early
    // exit (https://github.com/microsoft/playwright/blob/v1.65.1/packages/playwright/src/plugins/webServerPlugin.ts#L142);
    // `--ignore-lock` keeps it a foreground child
    // (https://github.com/withastro/astro/blob/astro@7.4.12/packages/astro/src/cli/preview/index.ts#L56-L62).
    command: 'node node_modules/astro/bin/astro.mjs preview --port 4321 --ignore-lock',
    url: 'http://localhost:4321/',
    reuseExistingServer: false,
    timeout: 30_000,
  },
});
