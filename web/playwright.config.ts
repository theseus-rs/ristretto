import { defineConfig, devices } from '@playwright/test';

const baseURL = process.env.PLAYGROUND_BASE_URL ?? 'http://127.0.0.1:4173/ristretto/playground/';
const configuredWorkers = Number(process.env.PLAYWRIGHT_WORKERS);
const workers =
  Number.isInteger(configuredWorkers) && configuredWorkers > 0 ? configuredWorkers : 1;

export default defineConfig({
  testDir: './tests/browser',
  timeout: 3_600_000,
  expect: { timeout: 5_000 },
  fullyParallel: true,
  workers,
  retries: 0,
  reporter: 'list',
  use: {
    baseURL,
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
  },
  projects: [
    { name: 'chromium', testIgnore: '**/firefox.spec.ts', use: { ...devices['Desktop Chrome'] } },
    {
      name: 'firefox',
      testMatch: [
        '**/firefox.spec.ts',
        '**/appearance.spec.ts',
        '**/languages.spec.ts',
        '**/controls.spec.ts',
      ],
      use: { ...devices['Desktop Firefox'] },
    },
    { name: 'webkit', testIgnore: '**/firefox.spec.ts', use: { ...devices['Desktop Safari'] } },
  ],
  webServer: process.env.PLAYGROUND_BASE_URL
    ? undefined
    : {
        command: 'npm run preview -- --port 4173 --strictPort',
        url: 'http://127.0.0.1:4173/ristretto/playground/',
        reuseExistingServer: !process.env.CI,
      },
});
