import { expect, test } from '@playwright/test';

const doomUrl = '/ristretto/doom/';

test('doom page integrates with product switcher, theme, help guide, controls, and responsive layout', async ({
  page,
}) => {
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(`pageerror: ${e.message}`));
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push(`console.error: ${m.text()}`);
  });

  await page.goto(`${doomUrl}?autorun=0`);
  await expect(page).toHaveTitle(/DOOM · Ristretto/);
  await expect(page.locator('#product')).toHaveValue('doom');
  await expect(page.locator('#product option')).toHaveText([
    'playground',
    'jshell',
    'desktop',
    'doom',
  ]);
  await expect(page.locator('.local-note')).toContainText('Your code stays on your device.');
  await expect(page.locator('#restart-btn')).toHaveText('Play');
  await expect(page.locator('#stop-btn')).toBeDisabled();

  // Sound toggle switches cleanly between On and Muted.
  const muteBtn = page.locator('#mute-btn');
  await expect(muteBtn).toHaveText('Sound: On');
  await expect(muteBtn).toHaveAttribute('aria-pressed', 'false');
  await muteBtn.click();
  await expect(muteBtn).toHaveText('Sound: Muted');
  await expect(muteBtn).toHaveAttribute('aria-pressed', 'true');
  await muteBtn.click();
  await expect(muteBtn).toHaveText('Sound: On');

  // Help guide describes DOOM and controls.
  await page.locator('.header-help summary').click();
  await expect(page.locator('#site-help')).toContainText('DOOM guide');
  await expect(page.locator('#site-help')).toContainText('Shareware DOOM v1.9');
  await page.locator('#close-help').click();

  // Responsive layout fits desktop and mobile without horizontal overflow.
  for (const width of [1920, 390]) {
    await page.setViewportSize({ width, height: 844 });
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(
      width,
    );
  }

  // Theme persists when switching between sibling products.
  await page.getByRole('button', { name: /^Color theme:/ }).click();
  const theme = await page.locator('html').getAttribute('data-theme');
  await page.locator('#product').selectOption('desktop');
  await expect(page).toHaveURL(/\/ristretto\/desktop\/$/);
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme!);

  await page.locator('#product').selectOption('doom');
  await expect(page).toHaveURL(/\/ristretto\/doom\/$/);
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme!);
  await page.locator('#stop-btn').click();
  expect(errors).toEqual([]);
});

test('doom auto-launches on load and runs under Wasm JIT with live VGA', async ({
  page,
  browserName,
}) => {
  test.setTimeout(240_000);
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(`pageerror: ${e.message}`));
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push(`console.error: ${m.text()}`);
  });

  await page.goto(doomUrl);

  const win = page.locator('.awt-window').first();
  await expect(win).toBeVisible({ timeout: 120_000 });
  await expect(win.locator('.awt-title')).toContainText('JPC x86');

  // Wait for FreeDOS to boot and auto-launch DOOM into Mode 13h graphics.
  await expect(page.locator('#console-output')).toContainText('DOOM VGA graphics active', {
    timeout: 120_000,
  });
  await expect(page.locator('#doom-status')).toContainText('Running');
  await expect(page.locator('#doom-speed')).toBeVisible({ timeout: 15_000 });
  await expect(page.locator('#doom-speed')).toContainText('MHz');

  // Verify the Wasm JIT backend actively compiled functions for DOOM.
  const jitCompiled = Number(
    (await page.locator('#doom-status').getAttribute('data-jit-compiled')) ?? '0',
  );
  expect(jitCompiled).toBeGreaterThan(1000);

  // Sample MHz and VGA frame hashes across Mode 13h execution.
  const mhzSamples: number[] = [];
  const frameHashes = new Set<string>();
  const sampleCanvasHash = () =>
    page.evaluate(() => {
      const canvas = document.querySelector<HTMLCanvasElement>('.awt-canvas');
      if (!canvas || canvas.width <= 0 || canvas.height <= 0) return { nonBlack: 0, hash: '0' };
      const ctx = canvas.getContext('2d');
      if (!ctx) return { nonBlack: 0, hash: '0' };
      const data = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
      let nonBlack = 0;
      let h = 2166136261 >>> 0;
      for (let i = 0; i < data.length; i += 16) {
        const r = data[i];
        const g = data[i + 1];
        const b = data[i + 2];
        if (r > 12 || g > 12 || b > 12) nonBlack++;
        h = Math.imul(h ^ ((r << 16) | (g << 8) | b), 16777619) >>> 0;
      }
      return { nonBlack, hash: h.toString(16) };
    });

  let maxNonBlack = 0;
  for (let i = 0; i < 18; i++) {
    await page.waitForTimeout(1000);
    const title = (await win.locator('.awt-title').textContent()) ?? '';
    const match = /([0-9]+\.[0-9]+)\s*MHz/.exec(title);
    if (match) {
      mhzSamples.push(Number.parseFloat(match[1]));
    }
    const { nonBlack, hash } = await sampleCanvasHash();
    maxNonBlack = Math.max(maxNonBlack, nonBlack);
    frameHashes.add(hash);
  }

  // Confirm live animating VGA frames and sustained Wasm JIT throughput.
  expect(maxNonBlack).toBeGreaterThan(20_000);
  expect(frameHashes.size).toBeGreaterThanOrEqual(2);
  expect(mhzSamples.length).toBeGreaterThanOrEqual(5);
  let bestWindowAvg = 0;
  for (let i = 0; i + 5 <= mhzSamples.length; i++) {
    const windowAvg = mhzSamples.slice(i, i + 5).reduce((a, b) => a + b, 0) / 5;
    bestWindowAvg = Math.max(bestWindowAvg, windowAvg);
  }
  const peakMhz = Math.max(...mhzSamples);
  const minSustainedMhz = process.env.CI ? 5.0 : browserName === 'chromium' ? 30.0 : 10.0;
  expect(
    bestWindowAvg,
    `expected >= ${minSustainedMhz.toFixed(1)} MHz sustained (5s window) in ${browserName} Wasm JIT, got best5s=${bestWindowAvg.toFixed(2)} MHz peak=${peakMhz.toFixed(2)} MHz samples=${mhzSamples.join(', ')}`,
  ).toBeGreaterThanOrEqual(minSustainedMhz);

  await page.locator('#stop-btn').click();
  await expect(page.locator('.awt-window')).toHaveCount(0);
  await expect(page.locator('#restart-btn')).toHaveText('Play');
  expect(errors).toEqual([]);
});
