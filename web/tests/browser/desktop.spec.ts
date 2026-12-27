import { expect, test } from '@playwright/test';

const desktopUrl = '/ristretto/desktop/';

async function countPaintedPixels(page: import('@playwright/test').Page) {
  return page.evaluate(() => {
    const canvases = Array.from(document.querySelectorAll<HTMLCanvasElement>('.awt-canvas'));
    let painted = 0;
    for (const canvas of canvases) {
      const ctx = canvas.getContext('2d');
      if (!ctx || canvas.width <= 0 || canvas.height <= 0) continue;
      const data = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
      const r0 = data[0];
      const g0 = data[1];
      const b0 = data[2];
      for (let i = 0; i < data.length; i += 4) {
        if (data[i + 3] > 0 && (data[i] !== r0 || data[i + 1] !== g0 || data[i + 2] !== b0)) {
          painted++;
        }
      }
    }
    return painted;
  });
}

test('desktop app defaults to local-only mode and integrates with product switcher', async ({
  page,
}) => {
  await page.goto(desktopUrl);
  await expect(page).toHaveTitle(/Desktop · Ristretto/);
  await expect(page.locator('#product')).toHaveValue('desktop');
  await expect(page.locator('#remote-fetch-toggle')).not.toBeChecked();
  await expect(page.locator('#remote-url-input')).toBeHidden();
  await expect(page.locator('.local-note')).toContainText('Your code stays on your device.');

  await page.locator('#remote-fetch-toggle').check();
  await expect(page.locator('#remote-url-input')).toBeVisible();
  await page.locator('#remote-fetch-toggle').uncheck();
  await expect(page.locator('#remote-url-input')).toBeHidden();
});

test('desktop launches AWT Classic, paints canvas, and responds to clicks', async ({ page }) => {
  await page.goto(desktopUrl);
  await page.locator('#preset-select').selectOption('awt-classic');
  await page.locator('#run-btn').click();

  const awtWindow = page.locator('.awt-window').first();
  await expect(awtWindow).toBeVisible({ timeout: 120_000 });
  await expect(awtWindow.locator('.awt-title')).toContainText('Ristretto AWT Classic');

  await expect
    .poll(() => countPaintedPixels(page), { timeout: 60_000, intervals: [500, 1000] })
    .toBeGreaterThan(500);

  const canvas = awtWindow.locator('.awt-canvas');
  const box = await canvas.boundingBox();
  expect(box).not.toBeNull();
  if (box) {
    await page.mouse.click(box.x + box.width * 0.5, box.y + box.height * 0.5);
  }

  await page.locator('#stop-btn').click();
  await expect(page.locator('.awt-window')).toHaveCount(0);
});

test('desktop launches SwingSet showcase, supports input, dragging, tabs, and L&F switching', async ({
  page,
}) => {
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(`pageerror: ${e.message}`));
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push(`console.error: ${m.text()}`);
  });

  await page.goto(desktopUrl);
  await page.locator('#preset-select').selectOption('swingset');
  await page.locator('#run-btn').click();

  const win = page.locator('.awt-window').first();
  await expect(win).toBeVisible({ timeout: 120_000 });
  await expect(win.locator('.awt-title')).toContainText('Ristretto SwingSet');
  await expect(win).toHaveClass(/\bfocused\b/, { timeout: 15_000 });

  await expect
    .poll(() => countPaintedPixels(page), { timeout: 60_000, intervals: [500, 1000] })
    .toBeGreaterThan(1000);
  await expect(page.locator('#desktop-status')).toContainText('Running', { timeout: 15_000 });

  const canvas = win.locator('.awt-canvas');
  const box = await canvas.boundingBox();
  expect(box).not.toBeNull();
  if (box) {
    // Click "Click Me!" button on Controls tab
    await page.mouse.click(box.x + 80, box.y + 88);
    await page.waitForTimeout(300);

    // Click inside JTextField and verify keyboard input (letters + punctuation) repaints canvas
    await page.mouse.click(box.x + 220, box.y + 390);
    await page.waitForTimeout(250);
    const beforeType = await canvas.evaluate((el: HTMLCanvasElement) => el.toDataURL());
    await page.keyboard.type(' OK-42!', { delay: 30 });
    await expect
      .poll(() => canvas.evaluate((el: HTMLCanvasElement) => el.toDataURL()), {
        timeout: 15_000,
        intervals: [300, 500],
      })
      .not.toBe(beforeType);
  }

  // Drag the window titlebar and confirm it stays moved instead of snapping back
  const titlebar = win.locator('.awt-titlebar');
  const tbBox = await titlebar.boundingBox();
  const winBoxBefore = await win.boundingBox();
  expect(tbBox).not.toBeNull();
  expect(winBoxBefore).not.toBeNull();
  if (tbBox && winBoxBefore) {
    await page.mouse.move(tbBox.x + 120, tbBox.y + tbBox.height / 2);
    await page.mouse.down();
    await page.mouse.move(tbBox.x + 240, tbBox.y + tbBox.height / 2 + 50, { steps: 8 });
    await page.mouse.up();
    await page.waitForTimeout(600);
    const winBoxAfter = await win.boundingBox();
    expect(winBoxAfter).not.toBeNull();
    if (winBoxAfter) {
      expect(winBoxAfter.x).toBeGreaterThan(winBoxBefore.x + 60);
      expect(winBoxAfter.y).toBeGreaterThan(winBoxBefore.y + 20);
    }
  }

  // Open Look & Feel menu and verify clicking the second L&F item switches cleanly
  const movedBox = await canvas.boundingBox();
  expect(movedBox).not.toBeNull();
  if (movedBox) {
    await page.mouse.click(movedBox.x + 42, movedBox.y + 12);
    await page.waitForTimeout(500);
    // Switch to Nimbus (second item under Look & Feel)
    await page.mouse.click(movedBox.x + 48, movedBox.y + 52);
    await page.waitForTimeout(1000);
  }

  // Close the window via the titlebar × button and verify stage resets cleanly
  await win.locator('.awt-win-btn.close').click();
  await expect(page.locator('.awt-window:visible')).toHaveCount(0, { timeout: 15_000 });
  await expect(page.locator('#empty-hint')).toBeVisible({ timeout: 10_000 });

  await page.locator('#stop-btn').click();
  expect(errors).toEqual([]);
});

test('desktop launches JPC x86 Emulator preset, boots Bochs BIOS, and paints VGA canvas', async ({
  page,
}) => {
  test.setTimeout(180_000);
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(`pageerror: ${e.message}`));
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push(`console.error: ${m.text()}`);
  });

  await page.goto(desktopUrl);
  await page.locator('#preset-select').selectOption('jpc-freedos');
  await page.locator('#run-btn').click();

  const win = page.locator('.awt-window').first();
  await expect(win).toBeVisible({ timeout: 120_000 });
  await expect(win.locator('.awt-title')).toContainText('JPC x86 — FreeDOS 1.4');

  await expect
    .poll(() => countPaintedPixels(page), { timeout: 60_000, intervals: [1000, 2000] })
    .toBeGreaterThan(2000);

  // Confirm the x86 BIOS actually booted inside JPC on the cooperative WASM runtime
  await expect(page.locator('#console-output')).toContainText('VGABios', { timeout: 90_000 });

  await page.locator('#stop-btn').click();
  await expect(page.locator('.awt-window')).toHaveCount(0);
  expect(errors).toEqual([]);
});

test('desktop runs JPC DOOM under Wasm JIT with live VGA', async ({ page, browserName }) => {
  test.setTimeout(240_000);
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(`pageerror: ${e.message}`));
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push(`console.error: ${m.text()}`);
  });

  await page.goto(desktopUrl);
  await page.locator('#preset-select').selectOption('jpc-doom');
  await page.locator('#run-btn').click();

  const win = page.locator('.awt-window').first();
  await expect(win).toBeVisible({ timeout: 120_000 });
  await expect(win.locator('.awt-title')).toContainText('JPC x86');

  // Wait for FreeDOS to boot and launch DOOM into Mode 13h graphics.
  await expect(page.locator('#console-output')).toContainText('DOOM VGA graphics active', {
    timeout: 120_000,
  });

  // Verify the Wasm JIT backend actively compiled functions for DOOM.
  const jitCompiled = Number(
    (await page.locator('#desktop-status').getAttribute('data-jit-compiled')) ?? '0',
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
  expect(errors).toEqual([]);
});

test('desktop launches Applet + LiveConnect and JNLP Web Start presets', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(`pageerror: ${e.message}`));
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push(`console.error: ${m.text()}`);
  });

  await page.goto(desktopUrl);

  // 1. Applet + LiveConnect
  await page.locator('#preset-select').selectOption('applet-liveconnect');
  await page.locator('#run-btn').click();

  const appletWin = page.locator('.awt-window').first();
  await expect(appletWin).toBeVisible({ timeout: 120_000 });
  await expect(page.locator('#liveconnect-bar')).toBeVisible();
  await expect
    .poll(() => countPaintedPixels(page), { timeout: 60_000, intervals: [500, 1000] })
    .toBeGreaterThan(200);

  // Click the "Call JS host" button inside the applet and verify the JS host bridge round-trip.
  const appletCanvas = appletWin.locator('.awt-canvas');
  const appletBox = await appletCanvas.boundingBox();
  expect(appletBox).not.toBeNull();
  if (appletBox) {
    await page.mouse.click(
      appletBox.x + appletBox.width * 0.5,
      appletBox.y + appletBox.height - 46,
    );
  }
  await expect(page.locator('#liveconnect-output')).toContainText('Host JS acknowledged call #1', {
    timeout: 15_000,
  });

  // 2. Switch directly to JNLP Web Start without stopping first (tests clean session restart).
  await page.locator('#preset-select').selectOption('jnlp-webstart');
  await page.locator('#run-btn').click();

  const jnlpWin = page.locator('.awt-window').first();
  await expect(jnlpWin).toBeVisible({ timeout: 120_000 });
  await expect(jnlpWin.locator('.awt-title')).toContainText('Ristretto JNLP Web Start');
  await expect
    .poll(() => countPaintedPixels(page), { timeout: 60_000, intervals: [500, 1000] })
    .toBeGreaterThan(200);
  await page.locator('#stop-btn').click();
  await expect(page.locator('.awt-window')).toHaveCount(0);
  expect(errors).toEqual([]);
});
