import { expect, test } from '@playwright/test';
import { JAVA_8, JAVA_21, JAVA_25 } from '../../shared/protocol';

test('Java 25 examples use compact main methods and preserve edited drafts', async ({ page }) => {
  await page.goto('./');
  const version = page.getByLabel('Java version');
  const compiler = page.getByLabel('Compiler');
  const editor = page.getByRole('textbox', { name: 'Java source code' });
  await expect(version).toHaveValue(String(JAVA_25));
  await expect(compiler).toHaveValue('ristretto');
  await expect(compiler).toBeVisible();
  for (const example of ['hello', 'collections', 'records']) {
    await page.getByLabel('Start with').selectOption(example);
    await expect(editor).toContainText('void main()');
    await expect(editor).not.toContainText('public class Main');
    await version.selectOption(String(JAVA_21));
    await expect(editor).toContainText('public static void main(String[] args)');
    await version.selectOption(String(JAVA_25));
    await expect(editor).toContainText('void main()');
  }
  await expect(page.locator('#main-help')).toContainText('compact source files');
  const custom = 'void main() { IO.println("saved draft"); }';
  await editor.fill(custom);
  await version.selectOption(String(JAVA_8));
  await expect(editor).toHaveText(custom);
  await compiler.selectOption('openjdk');
  await page.getByLabel('Language').selectOption('kotlin');
  await expect(compiler).toBeHidden();
  await page.getByLabel('Language').selectOption('java');
  await expect(compiler).toBeVisible();
  await expect(compiler).toHaveValue('openjdk');
  await expect(editor).toHaveText(custom);
  await version.selectOption(String(JAVA_25));
  await page.reload();
  await expect(version).toHaveValue(String(JAVA_25));
  await expect(compiler).toHaveValue('openjdk');
  await expect(editor).toHaveText(custom);
});

test('Cmd and Ctrl Enter run once without changing the source and reuse the warm Java worker', async ({
  page,
}) => {
  await page.goto('./');
  const editor = page.getByRole('textbox', { name: 'Java source code' });
  const code =
    'public class Main { public static void main(String[] args) { System.out.println("shortcut works"); } }';
  await editor.fill(code);
  // Wait for the background Java LSP worker to settle before counting execution workers.
  await expect(page.locator('#lsp-status')).toHaveAttribute('data-state', 'ready', {
    timeout: 120_000,
  });
  let workers = 0;
  page.on('worker', () => workers++);
  for (const modifier of ['Control', 'Meta']) {
    await editor.press(`${modifier}+Enter`);
    await expect(page.getByRole('button', { name: 'Stop', exact: true })).toBeEnabled();
    await editor.press(`${modifier}+Enter`);
    await expect(editor).toHaveText(code);
    await expect(editor.locator('.cm-line')).toHaveCount(1);
    await expect(page.getByRole('button', { name: 'Stop', exact: true })).toBeDisabled({
      timeout: 755_000,
    });
    await expect(page.locator('#status')).toContainText('Finished successfully');
    await expect(page.getByLabel('Console output')).toHaveText('shortcut works\n');
    await expect(editor).toHaveText(code);
  }
  await editor.press('End');
  await editor.press('Enter');
  await expect(editor.locator('.cm-line')).toHaveCount(2);
  expect(workers).toBe(1);
});

for (const failure of ['error', 'messageerror'] as const) {
  test(`a reused Java worker recovers from ${failure}`, async ({ page }) => {
    await page.addInitScript((failure) => {
      // Simulate transport failure only on the second request to the same execution worker.
      const seen = new WeakSet<Worker>();
      const originalPostMessage = Worker.prototype.postMessage;
      Worker.prototype.postMessage = function (this: Worker, payload: unknown, ...rest: unknown[]) {
        if (!payload || typeof payload !== 'object' || !('request' in payload)) {
          return originalPostMessage.apply(this, [payload, ...rest] as Parameters<
            typeof originalPostMessage
          >);
        }
        const { request } = payload as { request: { id: number } };
        if (seen.has(this)) {
          this.dispatchEvent(new Event(failure));
          return;
        }
        seen.add(this);
        this.dispatchEvent(new MessageEvent('message', { data: { id: request.id, type: 'done' } }));
      };
    }, failure);
    await page.goto('./');
    const compile = page.getByRole('button', { name: 'Compile', exact: true });
    const status = page.locator('#status');
    await compile.click();
    await expect(status).toContainText('Compiled successfully', { timeout: 120_000 });
    await compile.click();
    await expect(status).toContainText('Runtime error');
    await expect(compile).toBeEnabled();
    await compile.click();
    await expect(status).toContainText('Compiled successfully', { timeout: 120_000 });
  });
}

test('renders ANSI colors for compiler diagnostics and runtime output', async ({ page }) => {
  await page.addInitScript(() => {
    const originalPostMessage = Worker.prototype.postMessage;
    Worker.prototype.postMessage = function (this: Worker, payload: unknown, ...rest: unknown[]) {
      if (!payload || typeof payload !== 'object' || !('request' in payload)) {
        return originalPostMessage.apply(this, [payload, ...rest] as Parameters<
          typeof originalPostMessage
        >);
      }
      const { request } = payload as { request: { id: number; action: string } };
      const emit = (data: Record<string, unknown>) =>
        this.dispatchEvent(new MessageEvent('message', { data: { id: request.id, ...data } }));
      if (request.action === 'compile') {
        // Split an escape sequence across chunks to verify streaming ANSI parsing in the UI.
        emit({ type: 'phase', phase: 'compiling' });
        emit({ type: 'output', stream: 'stderr', text: '\x1b[1;' });
        emit({
          type: 'output',
          stream: 'stderr',
          text:
            '31merror[J0200]\x1b[0m\x1b[1m: incompatible types\x1b[0m\n' +
            ' \x1b[1;34m-->\x1b[0m Main.java:1:1\n' +
            '  \x1b[1;34m=\x1b[0m \x1b[1;32mhelp\x1b[0m: change type\n',
        });
        emit({ type: 'error', message: 'Compilation failed', reported: true });
      } else {
        emit({ type: 'phase', phase: 'running' });
        emit({
          type: 'output',
          stream: 'stdout',
          text: '\x1b[1;32mok\x1b[0m \x1b[38;2;10;20;30mrgb\x1b[0m ',
        });
        emit({ type: 'output', stream: 'stderr', text: '\x1b[33mwarn\x1b[0m' });
        emit({ type: 'done' });
      }
    };
  });

  await page.goto('./');
  await page.getByRole('button', { name: 'Compile', exact: true }).click();
  await expect(page.locator('#status')).toHaveAttribute('data-state', 'error', {
    timeout: 120_000,
  });
  await expect(page.getByLabel('Console output')).toContainText('error[J0200]: incompatible types');
  await expect(page.getByLabel('Console output')).not.toContainText('\x1b[');
  await expect(page.locator('#output .stderr[data-ansi="true"]')).toBeVisible();
  await expect(page.locator('#output .ansi-fg-red.ansi-bold')).toHaveText('error[J0200]');
  await expect(page.locator('#output .ansi-fg-blue.ansi-bold').first()).toHaveText('-->');
  await expect(page.locator('#output .ansi-fg-green.ansi-bold')).toHaveText('help');

  const red = await page
    .locator('#output .ansi-fg-red.ansi-bold')
    .evaluate((el) => getComputedStyle(el).color);
  const plainText = await page
    .locator('#output .stderr[data-ansi="true"]')
    .evaluate((el) => getComputedStyle(el).color);
  expect(red).not.toBe(plainText);

  await page.getByRole('button', { name: 'Run', exact: true }).click();
  await expect(page.locator('#status')).toContainText('Finished successfully', {
    timeout: 120_000,
  });
  await expect(page.getByLabel('Console output')).toHaveText('ok rgb warn');
  await expect(page.locator('#output .stdout .ansi-fg-green.ansi-bold')).toHaveText('ok');
  await expect(page.locator('#output .stdout span', { hasText: 'rgb' })).toHaveCSS(
    'color',
    'rgb(10, 20, 30)',
  );
  await expect(page.locator('#output .stderr[data-ansi="true"] .ansi-fg-yellow')).toHaveText(
    'warn',
  );
});

test('supports shareable URLs, embed mode, multi-file Java compilation, and bytecode disassembly', async ({
  page,
}) => {
  await page.goto('./');
  await page.getByLabel('Start with').selectOption('multifile');
  await expect(page.getByRole('tab', { name: 'Main.java' })).toBeVisible();
  await expect(page.getByRole('tab', { name: 'Greeter.java' })).toBeVisible();

  await page.getByRole('button', { name: 'Run', exact: true }).click();
  await expect(page.getByRole('textbox', { name: 'Main class' })).toBeDisabled();
  await expect(page.getByRole('button', { name: 'Stop', exact: true })).toBeDisabled({
    timeout: 755_000,
  });
  await expect(page.getByRole('textbox', { name: 'Main class' })).toBeEnabled();
  await expect(page.locator('#status')).toContainText('Finished successfully', { timeout: 1000 });
  await expect(page.getByLabel('Console output')).toContainText(
    'Hello from Greeter, Ristretto! ☕',
  );

  // Inspect generated bytecode in the Bytecode tab and clear it independently of Console output.
  await page.getByRole('tab', { name: /Bytecode/ }).click();
  await expect(page.locator('#bytecode-count')).toHaveText('2');
  await expect(page.getByLabel('Bytecode disassembly')).toContainText('Constant pool:');
  await expect(page.getByLabel('Bytecode disassembly')).toContainText('SHA-256 checksum');
  await expect(page.getByLabel('Bytecode disassembly')).toContainText('args_size=');
  await page.locator('#bytecode-class').selectOption('Greeter');
  await expect(page.getByLabel('Bytecode disassembly')).toContainText('public class Greeter');
  await page.getByRole('button', { name: 'Clear bytecode' }).click();
  await expect(page.locator('#bytecode-count')).toBeHidden();
  await expect(page.locator('#empty-bytecode')).toBeVisible();
  await page.getByRole('tab', { name: /Console/ }).click();
  await expect(page.getByRole('button', { name: 'Clear output' })).toBeVisible();
  await expect(page.getByLabel('Console output')).toContainText(
    'Hello from Greeter, Ristretto! ☕',
  );

  // Share link encodes the multi-file program into the URL hash and restores cleanly without
  // clobbering an existing localStorage draft unless the user edits the shared code.
  await page.locator('#share-menu summary').click();
  await page.getByRole('button', { name: 'Copy share link' }).click();
  await expect.poll(() => page.evaluate(() => location.hash)).toMatch(/^#code=/);
  const sharedHash = await page.evaluate(() => location.hash);

  const savedDraft = 'void main() { IO.println("keep local draft"); }';
  await page.getByRole('textbox', { name: 'Java source code' }).fill(savedDraft);
  await expect
    .poll(() => page.evaluate(() => localStorage.getItem('ristretto-playground-source-v2')))
    .toContain('keep local draft');

  await page.goto(`./?embed=1${sharedHash}`);
  await expect(page.locator('.site-header')).toBeHidden();
  await expect(page.locator('#open-full-playground')).toBeVisible();
  await expect(page.getByRole('tab', { name: 'Greeter.java' })).toBeVisible();
  await page.getByRole('tab', { name: 'Greeter.java' }).click();
  await expect(page.getByRole('textbox', { name: 'Java source code' })).toContainText(
    'Hello from Greeter',
  );

  await page.goto('./');
  await expect(page.getByRole('textbox', { name: 'Java source code' })).toHaveText(savedDraft);
});

test('JShell elapsed time advances during input, freezes, and survives completion and interruption', async ({
  page,
}) => {
  await page.goto('../jshell/');
  const status = page.locator('#shell-status');
  const elapsed = page.locator('#shell-elapsed');
  const input = page.getByRole('textbox', { name: 'JShell input' });
  const seconds = async () => Number.parseFloat((await elapsed.textContent())!);
  await expect(elapsed).toHaveText(/^\d+\.\d{2}s$/);
  await expect(status).toHaveAttribute('data-state', 'ready', { timeout: 755_000 });
  await input.fill('Thread.sleep(1200);');
  await input.press('Enter');
  await expect(status).toHaveAttribute('data-state', 'busy');
  const first = await seconds();
  await expect.poll(seconds).toBeGreaterThan(first + 0.3);
  await expect(status).toHaveAttribute('data-state', 'ready', { timeout: 755_000 });
  const final = await elapsed.textContent();
  await page.waitForTimeout(250);
  await expect(elapsed).toHaveText(final!);
  await input.fill('/var');
  await input.press('Tab');
  await expect(input).toHaveText('/vars', { timeout: 755_000 });
  await expect(elapsed).toHaveText(final!);
  await input.fill('while (true) {}');
  await input.press('Enter');
  expect(await seconds()).toBeLessThan(Number.parseFloat(final!));
  await expect.poll(seconds).toBeGreaterThan(0.2);
  await page.getByRole('button', { name: /Interrupt/ }).click();
  const interrupted = await elapsed.textContent();
  await page.waitForTimeout(250);
  await expect(elapsed).toHaveText(interrupted!);
  await page.getByRole('button', { name: 'Start session' }).click();
  await expect(status).toHaveAttribute('data-state', 'ready', { timeout: 755_000 });
  await input.fill('6 * 7');
  await input.press('Enter');
  await expect(status).toHaveAttribute('data-state', 'ready', { timeout: 755_000 });
  await expect(page.getByRole('log', { name: 'JShell transcript' })).toHaveText(/==> 42\s*$/);
});
