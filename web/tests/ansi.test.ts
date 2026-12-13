import { test } from 'node:test';
import assert from 'node:assert/strict';
import { AnsiStreamParser, ansiPresentation, isPlainStyle } from '../shared/ansi.ts';

test('passes plain text through without marking ANSI usage', () => {
  const parser = new AnsiStreamParser();
  const segments = parser.push('Hello, world!\n');
  assert.equal(parser.hasAnsi, false);
  assert.deepEqual(segments, [{ text: 'Hello, world!\n', style: {} }]);
  assert.equal(isPlainStyle(segments[0].style), true);
});

test('parses Ristretto annotated compiler diagnostics with ANSI color codes', () => {
  const parser = new AnsiStreamParser();
  const diagnostic =
    '\x1b[1;31merror[J0200]\x1b[0m\x1b[1m: incompatible types\x1b[0m\n' +
    ' \x1b[1;34m-->\x1b[0m Main.java:1:29\n' +
    '  \x1b[1;34m|\x1b[0m\n' +
    '\x1b[1;34m1 |\x1b[0m public class Main { int x = "wrong"; }\n' +
    '  \x1b[1;34m|\x1b[0m                             \x1b[1;31m^^^^^^^\x1b[0m\n' +
    '  \x1b[1;34m=\x1b[0m \x1b[1;32mhelp\x1b[0m: change type to String\n' +
    '  \x1b[1;34m=\x1b[0m \x1b[1;36mnote\x1b[0m: expected int\n';

  const segments = parser.push(diagnostic);
  assert.equal(parser.hasAnsi, true);

  const visible = segments.map((s) => s.text).join('');
  assert.equal(visible.includes('\x1b'), false);
  assert.ok(visible.includes('error[J0200]: incompatible types'));
  assert.ok(visible.includes('--> Main.java:1:29'));

  assert.equal(segments[0].text, 'error[J0200]');
  assert.deepEqual(ansiPresentation(segments[0].style), {
    className: 'ansi-bold ansi-fg-red',
  });
  assert.equal(segments[1].text, ': incompatible types');
  assert.deepEqual(ansiPresentation(segments[1].style), {
    className: 'ansi-bold',
  });
  const arrow = segments.find((s) => s.text === '-->');
  assert.ok(arrow);
  assert.deepEqual(ansiPresentation(arrow.style), {
    className: 'ansi-bold ansi-fg-blue',
  });
  const help = segments.find((s) => s.text === 'help');
  assert.ok(help);
  assert.deepEqual(ansiPresentation(help.style), {
    className: 'ansi-bold ansi-fg-green',
  });
  const note = segments.find((s) => s.text === 'note');
  assert.ok(note);
  assert.deepEqual(ansiPresentation(note.style), {
    className: 'ansi-bold ansi-fg-cyan',
  });
});

test('handles escape sequences split across arbitrary chunk boundaries', () => {
  const parser = new AnsiStreamParser();
  const full = 'pre\x1b[1;33mwarn\x1b[0m post';
  const collected = [];
  for (const ch of full) {
    collected.push(...parser.push(ch));
  }
  parser.flush();
  assert.equal(parser.hasAnsi, true);

  // Merge adjacent segments with identical presentations for comparison.
  const merged: { text: string; className: string }[] = [];
  for (const segment of collected) {
    const className = ansiPresentation(segment.style).className;
    const prev = merged.at(-1);
    if (prev && prev.className === className) prev.text += segment.text;
    else merged.push({ text: segment.text, className });
  }
  assert.deepEqual(merged, [
    { text: 'pre', className: '' },
    { text: 'warn', className: 'ansi-bold ansi-fg-yellow' },
    { text: ' post', className: '' },
  ]);
});

test('supports standard, bright, 256-color, and 24-bit truecolor SGR codes', () => {
  const parser = new AnsiStreamParser();
  const segments = parser.push(
    '\x1b[92;44mbright\x1b[39;49mplain' +
      '\x1b[38;5;9mhi-red\x1b[38;5;208morange\x1b[48;5;240mgray-bg\x1b[m' +
      '\x1b[38;2;12;34;56;48:2::200:210:220mrgb\x1b[0m',
  );
  assert.deepEqual(
    segments.map((s) => ({ text: s.text, ...ansiPresentation(s.style) })),
    [
      { text: 'bright', className: 'ansi-fg-bright-green ansi-bg-blue' },
      { text: 'plain', className: '' },
      { text: 'hi-red', className: 'ansi-fg-bright-red' },
      { text: 'orange', className: '', color: 'rgb(255, 135, 0)' },
      {
        text: 'gray-bg',
        className: '',
        color: 'rgb(255, 135, 0)',
        backgroundColor: 'rgb(88, 88, 88)',
      },
      {
        text: 'rgb',
        className: '',
        color: 'rgb(12, 34, 56)',
        backgroundColor: 'rgb(200, 210, 220)',
      },
    ],
  );
});

test('supports text attributes, turning attributes off, and inverse colors', () => {
  const parser = new AnsiStreamParser();
  const segments = parser.push(
    '\x1b[1;2;3;4;9mall\x1b[22;23;24;29moff' +
      '\x1b[7minv\x1b[31minv-red\x1b[42minv-both\x1b[27mnorm\x1b[0m',
  );
  assert.deepEqual(
    segments.map((s) => ({ text: s.text, ...ansiPresentation(s.style) })),
    [
      {
        text: 'all',
        className: 'ansi-bold ansi-dim ansi-italic ansi-underline ansi-strikethrough',
      },
      { text: 'off', className: '' },
      { text: 'inv', className: 'ansi-inverse' },
      {
        text: 'inv-red',
        className: '',
        color: 'var(--surface)',
        backgroundColor: 'var(--ansi-red)',
      },
      {
        text: 'inv-both',
        className: '',
        color: 'var(--ansi-green)',
        backgroundColor: 'var(--ansi-red)',
      },
      { text: 'norm', className: 'ansi-fg-red ansi-bg-green' },
    ],
  );
});

test('strips non-SGR CSI and OSC sequences without leaking raw escapes', () => {
  const parser = new AnsiStreamParser();
  const segments = parser.push(
    'a\x1b[2Kb\x1b]8;;https://example.com\x07link\x1b]8;;\x1b\\c\x1b(Bd',
  );
  assert.equal(parser.hasAnsi, true);
  assert.deepEqual(segments, [{ text: 'ablinkcd', style: {} }]);
});

test('resets parser state cleanly across runs', () => {
  const parser = new AnsiStreamParser();
  parser.push('\x1b[31mred');
  assert.equal(parser.hasAnsi, true);
  parser.reset();
  assert.equal(parser.hasAnsi, false);
  const segments = parser.push('fresh');
  assert.deepEqual(segments, [{ text: 'fresh', style: {} }]);
});
