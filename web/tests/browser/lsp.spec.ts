import { expect, test, type Locator } from '@playwright/test';

async function centerOfSubstring(
  editor: Locator,
  needle: string,
  occurrence = 0,
): Promise<{ x: number; y: number }> {
  const box = await editor.evaluate(
    (root, { target, skip }) => {
      let seen = 0;
      const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
      while (walker.nextNode()) {
        const node = walker.currentNode;
        const text = node.textContent ?? '';
        let searchFrom = 0;
        while (searchFrom < text.length) {
          const idx = text.indexOf(target, searchFrom);
          if (idx < 0) break;
          if (seen === skip) {
            const range = document.createRange();
            range.setStart(node, idx);
            range.setEnd(node, idx + target.length);
            const rect = range.getBoundingClientRect();
            if (rect.width > 0 && rect.height > 0) {
              return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 };
            }
          }
          seen++;
          searchFrom = idx + target.length;
        }
      }
      return null;
    },
    { target: needle, skip: occurrence },
  );
  if (!box) {
    throw new Error(`Could not locate "${needle}" (occurrence ${occurrence}) inside editor`);
  }
  return box;
}

test('Java LSP provides live diagnostics, quick fixes, formatting, completions, hover, code lenses, outline, multi-file definition, and rename', async ({
  page,
}) => {
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(error.message));

  await page.goto('./');
  const lspStatus = page.locator('#lsp-status');
  await expect(lspStatus).toHaveAttribute('data-state', 'ready', { timeout: 120_000 });
  await expect(lspStatus).toContainText('LSP · Java 25');

  // Output tabs place Bytecode last (Console, Problems, Outline, Bytecode).
  const outputTabs = page.locator('.output-tabs [role="tab"]');
  await expect(outputTabs).toHaveCount(4);
  await expect(outputTabs.nth(0)).toContainText('Console');
  await expect(outputTabs.nth(1)).toContainText('Problems');
  await expect(outputTabs.nth(2)).toContainText('Outline');
  await expect(outputTabs.nth(3)).toContainText('Bytecode');

  // Find/Replace panel opens at the top of the editor instead of the bottom.
  const editor = page.getByRole('textbox', { name: 'Java source code' });
  await editor.click();
  await page.keyboard.press(process.platform === 'darwin' ? 'Meta+f' : 'Control+f');
  await expect(page.locator('#editor .cm-panels-top .cm-search')).toBeVisible({ timeout: 5_000 });
  await expect(page.locator('#editor .cm-panels-bottom .cm-search')).toHaveCount(0);
  await page.keyboard.press('Escape');

  // Pressing Enter inside `{` auto-indents by 4 spaces (matching the formatter).
  await editor.fill('public class Main {\n}');
  const bracePoint = await centerOfSubstring(editor, '{');
  await page.mouse.click(bracePoint.x + 8, bracePoint.y);
  await page.keyboard.press('End');
  await page.keyboard.press('Enter');
  await page.keyboard.type('int x = 1;');
  await expect
    .poll(() =>
      editor.evaluate((el) =>
        Array.from(el.querySelectorAll('.cm-line'), (line) => line.textContent ?? '').join('\n'),
      ),
    )
    .toBe('public class Main {\n    int x = 1;\n}');
  await page.getByLabel('Start with').selectOption('hello');

  // Breadcrumbs & Outline reflect the default Java 25 compact source file.
  await expect(page.locator('#breadcrumbs')).toContainText('Main.java');
  await page.locator('#tab-outline').click();
  await expect(page.locator('#outline-content')).toContainText('main');

  // Code Lens bar renders a clickable Run lens above `void main()`.
  const runLens = page.locator('.cm-lsp-codelens-run').first();
  await expect(runLens).toBeVisible({ timeout: 15_000 });

  // Live diagnostics & auto-import quick fix via Problems tab.
  await editor.fill('public class Main {\n    ArrayList<String> items = new ArrayList<>();\n}\n');
  await expect(page.locator('#problems-count')).toBeVisible({ timeout: 15_000 });
  await page.locator('#tab-problems').click();
  await expect(page.locator('#problems-list')).toContainText('ArrayList');

  const importFix = page.locator('.problem-fix-btn', { hasText: /java\.util\.ArrayList/ }).first();
  await expect(importFix).toBeVisible({ timeout: 15_000 });
  await importFix.click();
  await expect(editor).toContainText('import java.util.ArrayList;');
  await expect(page.locator('#problems-count')).toBeHidden({ timeout: 15_000 });

  // Format button formats messy Java code cleanly.
  await editor.fill('public class Main{\nvoid run(){\nint x=1+2;\n}\n}\n');
  await page.locator('#format-code').click();
  await expect
    .poll(
      () =>
        editor.evaluate((el) =>
          Array.from(el.querySelectorAll('.cm-line'), (line) => line.textContent ?? '').join('\n'),
        ),
      { timeout: 15_000 },
    )
    .toBe('public class Main {\n    void run() {\n        int x = 1 + 2;\n    }\n}\n');

  // Member autocomplete triggers after typing `.` on a String receiver.
  await editor.fill(
    'public class Main {\n    void demo(String demoStr) {\n        demoStr\n    }\n}\n',
  );
  const receiverPoint = await centerOfSubstring(editor, 'demoStr', 1);
  await page.mouse.click(receiverPoint.x, receiverPoint.y);
  await page.keyboard.press('End');
  await page.keyboard.type('.');
  const completionList = page.locator('.cm-tooltip-autocomplete');
  await expect(completionList).toBeVisible({ timeout: 15_000 });
  await expect(completionList).toContainText('length');
  await page.keyboard.press('Escape');

  // Multi-file example: hover, F12 go-to-definition, and F2 cross-file rename.
  await page.getByLabel('Start with').selectOption('multifile');
  await expect(editor).toContainText('Greeter.greet');
  await expect(page.locator('#problems-count')).toBeHidden({ timeout: 15_000 });
  await expect(page.locator('.cm-lsp-codelens-run').first()).toBeVisible({ timeout: 15_000 });

  // Hover over `greet` in Main.java to see its method signature tooltip.
  const greetPoint = await centerOfSubstring(editor, 'greet');
  await page.mouse.move(greetPoint.x, greetPoint.y);
  const hoverBox = page.locator('.cm-lsp-hover');
  await expect(hoverBox).toBeVisible({ timeout: 15_000 });
  await expect(hoverBox).toContainText('greet');

  // Click `greet` in Main.java and press F12 -> navigates to Greeter.java tab.
  await page.mouse.click(greetPoint.x, greetPoint.y);
  await page.keyboard.press('F12');
  const greeterTab = page.getByRole('tab', { name: 'Greeter.java' });
  await expect(greeterTab).toHaveAttribute('aria-selected', 'true', { timeout: 15_000 });
  await expect(editor).toContainText('class Greeter');

  // Outline updates for Greeter.java.
  await page.locator('#tab-outline').click();
  await expect(page.locator('#outline-content')).toContainText('Greeter', { timeout: 15_000 });
  await expect(page.locator('#outline-content')).toContainText('greet', { timeout: 15_000 });

  // F2 rename on `greet` in Greeter.java updates both Greeter.java and Main.java.
  await expect(page.locator('.cm-lsp-codelens-btn').first()).toBeVisible({ timeout: 15_000 });
  const defGreetPoint = await centerOfSubstring(editor, 'greet');
  await page.mouse.click(defGreetPoint.x, defGreetPoint.y);
  await page.keyboard.press('F2');
  const renameBar = page.locator('#rename-bar');
  await expect(renameBar).toBeVisible({ timeout: 15_000 });
  const renameInput = page.locator('#rename-input');
  await expect(renameInput).toHaveValue('greet');
  await renameInput.fill('welcome');
  await page.locator('#rename-apply').click();
  await expect(renameBar).toBeHidden({ timeout: 15_000 });
  await expect(editor).toContainText('welcome(');
  await page.getByRole('tab', { name: 'Main.java' }).click();
  await expect(editor).toContainText('Greeter.welcome');

  // Switching to a non-Java language cleanly hides LSP chrome; switching back restores it.
  await page.getByLabel('Language').selectOption('kotlin');
  await expect(page.locator('#tab-problems')).toBeHidden();
  await expect(page.locator('#tab-outline')).toBeHidden();
  await expect(page.locator('#breadcrumbs')).toBeHidden();
  await page.getByLabel('Language').selectOption('java');
  await expect(page.locator('#tab-problems')).toBeVisible();
  await expect(page.locator('#tab-outline')).toBeVisible();
  await expect(lspStatus).toHaveAttribute('data-state', 'ready', { timeout: 120_000 });

  expect(errors).toEqual([]);
});

test('embed mode hides extra LSP IDE chrome and starts LSP lazily on editor focus', async ({
  page,
}) => {
  await page.goto('./?embed=1');
  await expect(page.locator('#breadcrumbs')).toBeHidden();
  await expect(page.locator('#tab-problems')).toBeHidden();
  await expect(page.locator('#tab-outline')).toBeHidden();
  await expect(page.locator('#lsp-status')).toHaveAttribute('data-state', 'idle');

  const editor = page.getByRole('textbox', { name: 'Java source code' });
  await editor.click();
  await expect(page.locator('#lsp-status')).toHaveAttribute('data-state', 'ready', {
    timeout: 120_000,
  });
});
