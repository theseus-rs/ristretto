import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { unzipSync, zipSync } from 'fflate';
import { buildJdkApiJar } from '../scripts/build-languages.mjs';
import {
  ASSET_SIZE_WARNING_LIMIT,
  GITHUB_PAGES_FILE_LIMIT,
  collectManifestAssets,
  validateManifestAssets,
} from '../scripts/manifest-assets.mjs';
import { extractLanguageTree, mergeArchives } from '../shared/archive.ts';
import { createRuntimeLoader, type AssetCacheStorage } from '../shared/assets.ts';
import {
  languageArchiveKey,
  resolveRuntimeAssets,
  type Asset,
  type RuntimeManifest,
} from '../shared/manifest.ts';

const encoder = new TextEncoder();
const decoder = new TextDecoder();

function makeZip(entries: Record<string, string | Uint8Array>): Uint8Array<ArrayBuffer> {
  const input: Record<string, Uint8Array> = {};
  for (const [name, value] of Object.entries(entries)) {
    input[name] = typeof value === 'string' ? encoder.encode(value) : value;
  }
  const zipped = zipSync(input, { level: 0 });
  const buffer = new ArrayBuffer(zipped.byteLength);
  const copy = new Uint8Array(buffer);
  copy.set(zipped);
  return copy;
}

function makeAsset(logicalName: string, bytes: Uint8Array<ArrayBuffer>): Asset {
  const sha256 = createHash('sha256').update(bytes).digest('hex');
  return {
    file: `${sha256.slice(0, 16)}-${logicalName}`,
    sha256,
    size: bytes.byteLength,
  };
}

function createMemoryCacheStorage() {
  const stores = new Map<string, Map<string, Uint8Array<ArrayBuffer>>>();
  const deletedUrls: string[] = [];
  const putUrls: string[] = [];
  const matchedUrls: string[] = [];
  const storage: AssetCacheStorage = {
    async open(name: string) {
      let store = stores.get(name);
      if (!store) {
        store = new Map();
        stores.set(name, store);
      }
      return {
        async match(request: RequestInfo | URL) {
          const key = typeof request === 'string' ? request : request.toString();
          matchedUrls.push(key);
          const bytes = store.get(key);
          return bytes ? new Response(bytes.slice()) : undefined;
        },
        async put(request: RequestInfo | URL, response: Response) {
          const key = typeof request === 'string' ? request : request.toString();
          putUrls.push(key);
          const buf = await response.arrayBuffer();
          store.set(key, new Uint8Array(buf));
        },
        async delete(request: RequestInfo | URL) {
          const key = typeof request === 'string' ? request : request.toString();
          deletedUrls.push(key);
          return store.delete(key);
        },
      };
    },
  };
  return { storage, stores, deletedUrls, putUrls, matchedUrls };
}

function makeManifest(overrides?: {
  kotlinBytes?: Uint8Array<ArrayBuffer>;
  jdkApiBytes?: Uint8Array<ArrayBuffer>;
  groovyBytes?: Uint8Array<ArrayBuffer>;
  jdk25Bytes?: Uint8Array<ArrayBuffer>;
  wasmBytes?: Uint8Array<ArrayBuffer>;
}) {
  const wasmBytes = overrides?.wasmBytes ?? new Uint8Array([0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0]);
  const jdk25Bytes = overrides?.jdk25Bytes ?? makeZip({ release: 'JAVA_VERSION="25"\n' });
  const kotlinBytes =
    overrides?.kotlinBytes ??
    makeZip({
      'kotlin-compiler-embeddable.jar': 'compiler-bytes',
      'browser-script.jar': 'bridge-bytes',
    });
  const jdkApiBytes =
    overrides?.jdkApiBytes ??
    makeZip({
      'jdk-api.jar': 'jdk-api-bytes',
    });
  const groovyBytes =
    overrides?.groovyBytes ??
    makeZip({
      'groovy.jar': 'groovy-bytes',
      'browser-script.jar': 'groovy-bridge',
    });

  const wasmAsset = makeAsset('runner.core.wasm', wasmBytes);
  const jdk25Asset = makeAsset('jdk-25.zip', jdk25Bytes);
  const kotlinAsset = makeAsset('kotlin.zip', kotlinBytes);
  const jdkApiAsset = makeAsset('jdk-25-api.zip', jdkApiBytes);
  const groovyAsset = makeAsset('groovy.zip', groovyBytes);

  const manifest: RuntimeManifest = {
    files: { 'runner.core.wasm': wasmAsset },
    jdks: { '25': { version: '25.0.4.10.1', ...jdk25Asset } },
    languages: {
      kotlin: { version: '2.4.10', javaVersion: 25, archives: [kotlinAsset, jdkApiAsset] },
      groovy: { version: '5.0.8', javaVersion: 25, archives: [groovyAsset] },
      scala2: { version: '2.13.18', javaVersion: 25, archives: [groovyAsset] },
      scala3: { version: '3.9.0', javaVersion: 25, archives: [groovyAsset] },
      clojure: { version: '1.12.6', javaVersion: 25, archives: [groovyAsset] },
    },
  };

  const payloads = new Map<string, Uint8Array<ArrayBuffer>>([
    [wasmAsset.file, wasmBytes],
    [jdk25Asset.file, jdk25Bytes],
    [kotlinAsset.file, kotlinBytes],
    [jdkApiAsset.file, jdkApiBytes],
    [groovyAsset.file, groovyBytes],
  ]);

  return {
    manifest,
    payloads,
    assets: { wasmAsset, jdk25Asset, kotlinAsset, jdkApiAsset, groovyAsset },
  };
}

test('merges multiple language archives into /languages and ignores non-language assets', () => {
  const kotlinZip = makeZip({
    'kotlin-compiler.jar': 'compiler',
    'browser-script.jar': 'bridge',
  });
  const jdkApiZip = makeZip({
    'jdk-api.jar': 'api-classes',
  });
  const jdkZip = makeZip({
    release: 'JAVA_VERSION="25"',
  });

  const tree = extractLanguageTree([
    ['runner.core.wasm', new Uint8Array([0, 97, 115, 109])],
    ['jdk.zip', jdkZip],
    [languageArchiveKey(0, 'kotlin.zip'), kotlinZip],
    [languageArchiveKey(1, 'jdk-25-api.zip'), jdkApiZip],
  ]);

  assert.deepEqual(Object.keys(tree.dir ?? {}).sort(), [
    'browser-script.jar',
    'jdk-api.jar',
    'kotlin-compiler.jar',
  ]);
  assert.equal(decoder.decode(tree.dir!['kotlin-compiler.jar'].source), 'compiler');
  assert.equal(decoder.decode(tree.dir!['browser-script.jar'].source), 'bridge');
  assert.equal(decoder.decode(tree.dir!['jdk-api.jar'].source), 'api-classes');

  // Legacy single language.zip key and empty Java target remain supported.
  const legacy = extractLanguageTree([['language.zip', jdkApiZip]]);
  assert.deepEqual(Object.keys(legacy.dir ?? {}), ['jdk-api.jar']);
  const empty = extractLanguageTree([['jdk.zip', jdkZip]]);
  assert.deepEqual(Object.keys(empty.dir ?? {}), []);
});

test('merges overlapping and nested directories across archives without clobbering siblings', () => {
  const part1 = makeZip({
    'META-INF/': new Uint8Array(0),
    'lib/shared/a.jar': 'first',
    'root-a.jar': 'root1',
  });
  const part2 = makeZip({
    'META-INF/': new Uint8Array(0),
    'META-INF/NOTICE': 'notice',
    'lib/shared/b.jar': 'second',
    'lib/extra/c.jar': 'third',
    'root-b.jar': 'root2',
  });

  const tree = mergeArchives([part1, part2]);
  assert.deepEqual(Object.keys(tree.dir ?? {}).sort(), [
    'META-INF',
    'lib',
    'root-a.jar',
    'root-b.jar',
  ]);
  assert.equal(decoder.decode(tree.dir!['META-INF'].dir!['NOTICE'].source), 'notice');
  assert.deepEqual(Object.keys(tree.dir!['lib'].dir!['shared'].dir ?? {}).sort(), [
    'a.jar',
    'b.jar',
  ]);
  assert.equal(decoder.decode(tree.dir!['lib'].dir!['shared'].dir!['a.jar'].source), 'first');
  assert.equal(decoder.decode(tree.dir!['lib'].dir!['shared'].dir!['b.jar'].source), 'second');
  assert.equal(decoder.decode(tree.dir!['lib'].dir!['extra'].dir!['c.jar'].source), 'third');
});

test('rejects path traversal, __proto__, and file/directory conflicts across multiple archives', () => {
  const safe = makeZip({ 'ok.jar': 'safe' });
  for (const badPath of [
    '../escape.jar',
    'nested/../../escape.jar',
    '__proto__/evil',
    'a/__proto__/b',
  ]) {
    const malicious = makeZip({ [badPath]: 'bad' });
    assert.throws(() => mergeArchives([safe, malicious]), /Invalid runtime archive path/);
    assert.throws(() => mergeArchives([malicious, safe]), /Invalid runtime archive path/);
  }

  const fileAtPath = makeZip({ conflict: 'file-contents' });
  const dirAtPath = makeZip({ 'conflict/child.jar': 'child-contents' });
  assert.throws(() => mergeArchives([fileAtPath, dirAtPath]), /Conflicting runtime archive path/);
  assert.throws(() => mergeArchives([dirAtPath, fileAtPath]), /Conflicting runtime archive path/);
});

test('resolves single- and multi-archive runtime assets and validates missing entries', () => {
  const { manifest, assets } = makeManifest();

  assert.deepEqual(
    resolveRuntimeAssets(manifest, 25, 'java').map(([key]) => key),
    ['runner.core.wasm', 'jdk.zip'],
  );
  assert.deepEqual(
    resolveRuntimeAssets(manifest, 25, 'groovy').map(([key, entry]) => [key, entry.file]),
    [
      ['runner.core.wasm', assets.wasmAsset.file],
      ['jdk.zip', assets.jdk25Asset.file],
      [languageArchiveKey(0, assets.groovyAsset.file), assets.groovyAsset.file],
    ],
  );
  assert.deepEqual(
    resolveRuntimeAssets(manifest, 25, 'kotlin').map(([key, entry]) => [key, entry.file]),
    [
      ['runner.core.wasm', assets.wasmAsset.file],
      ['jdk.zip', assets.jdk25Asset.file],
      [languageArchiveKey(0, assets.kotlinAsset.file), assets.kotlinAsset.file],
      [languageArchiveKey(1, assets.jdkApiAsset.file), assets.jdkApiAsset.file],
    ],
  );
  assert.throws(() => resolveRuntimeAssets(manifest, 17, 'java'), /Missing JDK manifest entry/);

  const broken: RuntimeManifest = {
    ...manifest,
    languages: {
      ...manifest.languages,
      kotlin: { version: '2.4.10', javaVersion: 25, archives: [] },
    },
  };
  assert.throws(() => resolveRuntimeAssets(broken, 25, 'kotlin'), /Missing language archives/);
});

test('verifies SHA-256 and caches each language archive independently across Kotlin upgrades', async () => {
  const v1 = makeManifest();
  const { storage, putUrls } = createMemoryCacheStorage();
  const fetchedUrls: string[] = [];
  const fetchImpl: typeof fetch = async (input) => {
    const url = typeof input === 'string' ? input : input.toString();
    fetchedUrls.push(url);
    const file = url.split('/').at(-1)!;
    const bytes = v1.payloads.get(file);
    return bytes
      ? new Response(bytes.slice(), { status: 200 })
      : new Response('missing', { status: 404 });
  };

  const assetRoot = new URL('https://example.test/ristretto/runtime/');
  const loader1 = createRuntimeLoader({
    manifest: v1.manifest,
    assetRoot,
    fetchImpl,
    cacheStorage: storage,
  });

  const updates: { loaded: number; total: number }[] = [];
  const loadedAssets = await loader1.loadRuntime(
    25,
    (progress) => updates.push(progress),
    'kotlin',
  );
  const expectedTotal =
    v1.assets.wasmAsset.size +
    v1.assets.jdk25Asset.size +
    v1.assets.kotlinAsset.size +
    v1.assets.jdkApiAsset.size;

  assert.equal(updates.at(-1)?.loaded, expectedTotal);
  assert.equal(updates.at(-1)?.total, expectedTotal);
  assert.equal(fetchedUrls.length, 4);
  assert.equal(putUrls.length, 4);

  const tree = extractLanguageTree(loadedAssets);
  assert.deepEqual(Object.keys(tree.dir ?? {}).sort(), [
    'browser-script.jar',
    'jdk-api.jar',
    'kotlin-compiler-embeddable.jar',
  ]);

  // Repeat load in the same session reuses in-memory retained assets with zero fetches.
  fetchedUrls.length = 0;
  await loader1.loadRuntime(25, () => {}, 'kotlin');
  assert.equal(fetchedUrls.length, 0);

  // Simulate a new page load after upgrading Kotlin while jdk-25-api.zip stays identical.
  const upgradedKotlinBytes = makeZip({
    'kotlin-compiler-embeddable.jar': 'compiler-v2-bytes',
    'browser-script.jar': 'bridge-v2-bytes',
  });
  const v2 = makeManifest({
    kotlinBytes: upgradedKotlinBytes,
    jdkApiBytes: v1.payloads.get(v1.assets.jdkApiAsset.file)!,
    jdk25Bytes: v1.payloads.get(v1.assets.jdk25Asset.file)!,
    wasmBytes: v1.payloads.get(v1.assets.wasmAsset.file)!,
  });
  assert.equal(v2.assets.jdkApiAsset.file, v1.assets.jdkApiAsset.file);
  assert.notEqual(v2.assets.kotlinAsset.file, v1.assets.kotlinAsset.file);

  const v2Fetched: string[] = [];
  const loader2 = createRuntimeLoader({
    manifest: v2.manifest,
    assetRoot,
    cacheStorage: storage,
    fetchImpl: async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      v2Fetched.push(url);
      const file = url.split('/').at(-1)!;
      const bytes = v2.payloads.get(file);
      return bytes
        ? new Response(bytes.slice(), { status: 200 })
        : new Response('missing', { status: 404 });
    },
  });

  const v2Loaded = await loader2.loadRuntime(25, () => {}, 'kotlin');
  // Only the upgraded kotlin.zip hits the network; jdk-25-api.zip, jdk-25.zip, and wasm hit Cache API.
  assert.deepEqual(v2Fetched, [new URL(v2.assets.kotlinAsset.file, assetRoot).href]);
  const v2Tree = extractLanguageTree(v2Loaded);
  assert.equal(
    decoder.decode(v2Tree.dir!['kotlin-compiler-embeddable.jar'].source),
    'compiler-v2-bytes',
  );
  assert.equal(decoder.decode(v2Tree.dir!['jdk-api.jar'].source), 'jdk-api-bytes');
});

test('evicts only a corrupted archive part on SHA-256 mismatch and retries cleanly', async () => {
  const { manifest, payloads, assets } = makeManifest();
  const { storage, stores, deletedUrls } = createMemoryCacheStorage();
  const assetRoot = new URL('https://example.test/ristretto/runtime/');

  // Seed a corrupted jdk-25-api.zip into Cache API while network serves valid bytes.
  const cache = await storage.open('ristretto-playground-assets-v2');
  const jdkApiUrl = new URL(assets.jdkApiAsset.file, assetRoot).href;
  const corrupted = new Uint8Array(assets.jdkApiAsset.size);
  corrupted.fill(0xff);
  await cache.put(jdkApiUrl, new Response(corrupted));

  const fetchedFiles: string[] = [];
  const loader = createRuntimeLoader({
    manifest,
    assetRoot,
    cacheStorage: storage,
    fetchImpl: async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      const file = url.split('/').at(-1)!;
      fetchedFiles.push(file);
      return new Response(payloads.get(file)!.slice(), { status: 200 });
    },
  });

  await assert.rejects(
    () => loader.loadRuntime(25, () => {}, 'kotlin'),
    /The downloaded runtime was incomplete/,
  );
  assert.deepEqual(deletedUrls, [jdkApiUrl]);
  assert.equal(stores.get('ristretto-playground-assets-v2')?.has(jdkApiUrl), false);

  // Retry fetches only the previously corrupted jdk-25-api.zip; sibling archives stay retained.
  fetchedFiles.length = 0;
  const retried = await loader.loadRuntime(25, () => {}, 'kotlin');
  assert.deepEqual(fetchedFiles, [assets.jdkApiAsset.file]);
  const tree = extractLanguageTree(retried);
  assert.equal(decoder.decode(tree.dir!['jdk-api.jar'].source), 'jdk-api-bytes');
});

test('loads multi-archive runtimes even when browser Cache API throws', async () => {
  const { manifest, payloads } = makeManifest();
  const throwingStorage: AssetCacheStorage = {
    async open() {
      throw new Error('Storage unavailable');
    },
  };
  const loader = createRuntimeLoader({
    manifest,
    assetRoot: new URL('https://example.test/ristretto/runtime/'),
    cacheStorage: throwingStorage,
    fetchImpl: async (input) => {
      const file = (typeof input === 'string' ? input : input.toString()).split('/').at(-1)!;
      return new Response(payloads.get(file)!.slice(), { status: 200 });
    },
  });
  const loaded = await loader.loadRuntime(25, () => {}, 'kotlin');
  const tree = extractLanguageTree(loaded);
  assert.ok(tree.dir!['jdk-api.jar']?.source);
  assert.ok(tree.dir!['kotlin-compiler-embeddable.jar']?.source);
});

test('validates multi-archive manifests, deduplicates shared assets, and enforces GitHub Pages file limits', () => {
  const hashA = 'a'.repeat(64);
  const hashB = 'b'.repeat(64);
  const hashC = 'c'.repeat(64);
  const hashD = 'd'.repeat(64);
  const sharedJdkApi = {
    file: `${hashD.slice(0, 16)}-jdk-25-api.zip`,
    sha256: hashD,
    size: 39_000_000,
  };

  const valid = {
    files: {
      'runner.core.wasm': {
        file: `${hashA.slice(0, 16)}-runner.core.wasm`,
        sha256: hashA,
        size: 15_000_000,
      },
    },
    jdks: {
      '25': {
        version: '25.0.4.10.1',
        file: `${hashB.slice(0, 16)}-jdk-25.zip`,
        sha256: hashB,
        size: 55_000_000,
      },
    },
    languages: {
      kotlin: {
        version: '2.4.10',
        javaVersion: 25,
        archives: [
          { file: `${hashC.slice(0, 16)}-kotlin.zip`, sha256: hashC, size: 61_000_000 },
          sharedJdkApi,
        ],
      },
      groovy: {
        version: '5.0.8',
        javaVersion: 25,
        archives: [sharedJdkApi],
      },
    },
  };

  const warnings: string[] = [];
  const unique = validateManifestAssets(valid, { warn: (msg) => warnings.push(msg) });
  assert.equal(unique.length, 4);
  assert.equal(warnings.length, 0);

  // Warning threshold triggers without throwing when below the 100 MiB hard limit.
  const nearLimit = structuredClone(valid);
  nearLimit.languages.kotlin.archives[0].size = ASSET_SIZE_WARNING_LIMIT;
  validateManifestAssets(nearLimit, { warn: (msg) => warnings.push(msg) });
  assert.equal(warnings.length, 1);
  assert.match(warnings[0], /approaching GitHub's 100 MiB per-file limit/);

  // Hard cap rejects any archive part >= 100 MiB, including secondary language archives.
  const overLimit = structuredClone(valid);
  overLimit.languages.kotlin.archives[1] = {
    ...sharedJdkApi,
    size: GITHUB_PAGES_FILE_LIMIT,
  };
  overLimit.languages.groovy.archives[0] = overLimit.languages.kotlin.archives[1];
  assert.throws(() => validateManifestAssets(overLimit), /exceeds GitHub's 100 MiB file limit/);

  // Rejects empty language archives.
  const emptyArchives = structuredClone(valid);
  emptyArchives.languages.kotlin.archives = [];
  assert.throws(() => collectManifestAssets(emptyArchives), /must define at least one archive/);

  // Rejects conflicting metadata for the same filename.
  const conflicting = structuredClone(valid);
  conflicting.languages.groovy.archives = [{ ...sharedJdkApi, size: sharedJdkApi.size + 1 }];
  assert.throws(() => collectManifestAssets(conflicting), /Conflicting manifest entries/);

  // Rejects malformed filenames and digests.
  const badName = structuredClone(valid);
  badName.languages.kotlin.archives[0].file = '../escape.zip';
  assert.throws(() => validateManifestAssets(badName), /Invalid manifest asset filename/);

  const badDigest = structuredClone(valid);
  badDigest.languages.kotlin.archives[0].sha256 = 'not-a-sha256';
  assert.throws(() => validateManifestAssets(badDigest), /Invalid SHA-256 digest/);
});

test('buildJdkApiJar extracts only module class files deterministically without module-info', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'ristretto-jdk-api-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const jdkImage = join(root, 'image');
  const jdkModules = join(root, 'jmods');
  mkdirSync(jdkImage, { recursive: true });
  mkdirSync(jdkModules, { recursive: true });

  writeFileSync(join(jdkImage, 'release'), 'JAVA_VERSION="25"\nMODULES="java.base java.logging"\n');

  const writeJmod = (moduleName: string, entries: Record<string, string>) => {
    const zip = makeZip(entries);
    const jmod = new Uint8Array(4 + zip.byteLength);
    // JMOD header magic ("JM\x01\x00") followed by ZIP payload.
    jmod.set([0x4a, 0x4d, 0x01, 0x00], 0);
    jmod.set(zip, 4);
    writeFileSync(join(jdkModules, `${moduleName}.jmod`), jmod);
  };

  writeJmod('java.base', {
    'classes/java/lang/Object.class': 'object-class',
    'classes/module-info.class': 'base-module-info',
    'bin/java': 'binary-ignored',
  });
  writeJmod('java.logging', {
    'classes/java/util/logging/Logger.class': 'logger-class',
    'classes/module-info.class': 'logging-module-info',
    'legal/LICENSE': 'license-ignored',
  });

  const jar1 = buildJdkApiJar(jdkImage, jdkModules);
  const jar2 = buildJdkApiJar(jdkImage, jdkModules);
  assert.deepEqual(jar1, jar2);

  const extracted = unzipSync(jar1);
  assert.deepEqual(Object.keys(extracted).sort(), [
    'java/lang/Object.class',
    'java/util/logging/Logger.class',
  ]);
  assert.equal(decoder.decode(extracted['java/lang/Object.class']), 'object-class');
  assert.equal(decoder.decode(extracted['java/util/logging/Logger.class']), 'logger-class');
});
