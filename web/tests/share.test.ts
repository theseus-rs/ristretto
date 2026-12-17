import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  buildEmbedHtml,
  buildShareUrl,
  decodeShareHash,
  encodeShareHash,
  parseEmbedOptions,
  SHARE_HASH_PREFIX,
} from '../playground/share.ts';

test('round-trips Java single-file and multi-file shared URLs', () => {
  const hash = encodeShareHash({
    language: 'java',
    javaVersion: 21,
    className: 'example.Main',
    source:
      'package example;\npublic class Main { public static void main(String[] a) { System.out.println(Greeter.hi()); } }\n',
    files: [
      {
        className: 'example.Greeter',
        source: 'package example;\npublic class Greeter { static String hi() { return "☕"; } }\n',
      },
    ],
  });
  assert.ok(hash.startsWith(SHARE_HASH_PREFIX));
  const decoded = decodeShareHash(hash);
  assert.deepEqual(decoded, {
    language: 'java',
    javaVersion: 21,
    className: 'example.Main',
    source:
      'package example;\npublic class Main { public static void main(String[] a) { System.out.println(Greeter.hi()); } }\n',
    files: [
      {
        className: 'example.Greeter',
        source: 'package example;\npublic class Greeter { static String hi() { return "☕"; } }\n',
      },
    ],
  });
});

test('round-trips script languages including Scala versions', () => {
  const scala2Hash = encodeShareHash({
    language: 'scala',
    scalaVersion: '2.13',
    source: 'println("hello scala 2")',
  });
  assert.deepEqual(decodeShareHash(scala2Hash), {
    language: 'scala',
    scalaVersion: '2.13',
    source: 'println("hello scala 2")',
  });

  const kotlinHash = encodeShareHash({
    language: 'kotlin',
    source: 'println("hello kotlin")',
  });
  assert.deepEqual(decodeShareHash(kotlinHash), {
    language: 'kotlin',
    source: 'println("hello kotlin")',
  });
});

test('ignores invalid, missing, or corrupted share hashes', () => {
  assert.equal(decodeShareHash(''), undefined);
  assert.equal(decodeShareHash('#other=abc'), undefined);
  assert.equal(decodeShareHash('#code=!!!not-base64!!!'), undefined);
  assert.equal(decodeShareHash('#code=AAAA'), undefined);
});

test('parses embed query options and builds share/embed URLs and iframe HTML', () => {
  assert.deepEqual(parseEmbedOptions(''), { embed: false, autorun: false });
  assert.deepEqual(parseEmbedOptions('?embed=1'), { embed: true, autorun: false });
  assert.deepEqual(parseEmbedOptions('?embed=true&autorun=1'), { embed: true, autorun: true });

  const shareUrl = buildShareUrl('https://theseus-rs.github.io/ristretto/playground/?embed=1#old', {
    language: 'java',
    javaVersion: 25,
    className: 'Main',
    source: 'void main() {}',
  });
  const parsed = new URL(shareUrl);
  assert.equal(parsed.searchParams.has('embed'), false);
  assert.ok(parsed.hash.startsWith(SHARE_HASH_PREFIX));

  const embedUrl = buildShareUrl(
    'https://theseus-rs.github.io/ristretto/playground/',
    { language: 'java', javaVersion: 25, className: 'Main', source: 'void main() {}' },
    { embed: true, autorun: true },
  );
  const parsedEmbed = new URL(embedUrl);
  assert.equal(parsedEmbed.searchParams.get('embed'), '1');
  assert.equal(parsedEmbed.searchParams.get('autorun'), '1');

  const html = buildEmbedHtml(embedUrl);
  assert.ok(html.startsWith('<iframe src="'));
  assert.ok(html.includes('embed=1&amp;autorun=1#code='));
  assert.ok(html.endsWith('</iframe>'));
});

test('round-trips non-default Java compiler selection in share hashes', () => {
  const defaultHash = encodeShareHash({
    language: 'java',
    javaVersion: 25,
    javaCompiler: 'ristretto',
    className: 'Main',
    source: 'void main() {}',
  });
  assert.equal(decodeShareHash(defaultHash)?.javaCompiler, undefined);

  const openJdkHash = encodeShareHash({
    language: 'java',
    javaVersion: 25,
    javaCompiler: 'openjdk',
    className: 'Main',
    source: 'void main() {}',
  });
  assert.equal(decodeShareHash(openJdkHash)?.javaCompiler, 'openjdk');
});
