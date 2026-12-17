import assert from 'node:assert/strict';
import test from 'node:test';
import { Text } from '@codemirror/state';
import {
  classNameToUri,
  completionKindToCm,
  lspPositionToOffset,
  offsetToLspPosition,
  symbolKindLabel,
  uriToDisplayName,
} from '../playground/lsp/types';

test('converts UTF-16 CodeMirror offsets and LSP positions accurately including emoji', () => {
  // ☕ is 1 UTF-16 code unit; 🚀 is a surrogate pair (2 UTF-16 code units).
  const doc = Text.of(['String s = "☕🚀x";', 'int y = 42;']);
  const xOffset = doc.line(1).text.indexOf('x');
  assert.equal(xOffset, 15);

  const pos = offsetToLspPosition(doc, xOffset);
  assert.deepEqual(pos, { line: 0, character: 15 });
  assert.equal(lspPositionToOffset(doc, pos), xOffset);

  const line2Offset = doc.line(2).from + 4;
  const pos2 = offsetToLspPosition(doc, line2Offset);
  assert.deepEqual(pos2, { line: 1, character: 4 });
  assert.equal(lspPositionToOffset(doc, pos2), line2Offset);

  // Out-of-bounds positions clamp safely.
  assert.equal(lspPositionToOffset(doc, { line: 99, character: 999 }), doc.length);
  assert.equal(lspPositionToOffset(doc, { line: -1, character: -5 }), 0);
});

test('maps class names to workspace URIs and display filenames consistently', () => {
  assert.equal(classNameToUri('Main'), 'file:///workspace/Main.java');
  assert.equal(classNameToUri('demo.app.Greeter'), 'file:///workspace/demo/app/Greeter.java');
  assert.equal(classNameToUri('  '), 'file:///workspace/Main.java');
  assert.equal(uriToDisplayName('file:///workspace/demo/app/Greeter.java'), 'Greeter.java');
  assert.equal(uriToDisplayName('file:///workspace/Main.java'), 'Main.java');
});

test('maps LSP symbol and completion kinds to readable editor classifications', () => {
  assert.equal(symbolKindLabel(5), 'class');
  assert.equal(symbolKindLabel(6), 'method');
  assert.equal(symbolKindLabel(8), 'field');
  assert.equal(symbolKindLabel(9), 'constructor');
  assert.equal(symbolKindLabel(11), 'interface');
  assert.equal(completionKindToCm(2), 'method');
  assert.equal(completionKindToCm(5), 'property');
  assert.equal(completionKindToCm(6), 'variable');
  assert.equal(completionKindToCm(7), 'class');
  assert.equal(completionKindToCm(14), 'keyword');
});
