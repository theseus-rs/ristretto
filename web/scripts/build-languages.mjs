import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { delimiter, join } from 'node:path';
import { unzipSync, zipSync } from 'fflate';
import languages from '../languages.json' with { type: 'json' };

const ARCHIVE_MTIME = new Date('2026-01-01T00:00:00Z');
const RETRYABLE_STATUSES = new Set([408, 429]);

function defaultSleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** Parse an HTTP `Retry-After` header (delta-seconds or HTTP-date) into milliseconds. */
export function parseRetryAfterMs(headerValue, nowMs = Date.now()) {
  if (!headerValue) return undefined;
  const trimmed = headerValue.trim();
  if (!trimmed) return undefined;
  if (/^\d+$/.test(trimmed)) return Number(trimmed) * 1000;
  const parsed = Date.parse(trimmed);
  if (Number.isFinite(parsed)) return Math.max(0, parsed - nowMs);
  return undefined;
}

function isRetryableStatus(status) {
  return RETRYABLE_STATUSES.has(status) || (status >= 500 && status < 600);
}

/** Download a pinned Maven artifact with exponential backoff and `Retry-After` handling. */
export async function fetchArtifactBytes(
  entry,
  {
    maxAttempts = 6,
    baseDelayMs = 1000,
    maxDelayMs = 60_000,
    fetchImpl = fetch,
    sleep = defaultSleep,
    random = Math.random,
    now = Date.now,
  } = {},
) {
  for (let attempt = 1; attempt <= maxAttempts; attempt++) {
    const computeBackoff = (retryAfterHeader) => {
      const retryAfterMs = parseRetryAfterMs(retryAfterHeader, now());
      if (retryAfterMs !== undefined) return Math.min(maxDelayMs, retryAfterMs);
      const exponential = Math.min(maxDelayMs, baseDelayMs * 2 ** (attempt - 1));
      const jitter = Math.floor(random() * Math.min(500, baseDelayMs));
      return Math.min(maxDelayMs, exponential + jitter);
    };

    try {
      const response = await fetchImpl(entry.url);
      if (response.ok) {
        return Buffer.from(await response.arrayBuffer());
      }
      const status = response.status;
      const retryAfter = response.headers?.get?.('retry-after') ?? null;
      await response.body?.cancel?.().catch(() => {});
      if (!isRetryableStatus(status) || attempt === maxAttempts) {
        throw new Error(`Could not download ${entry.file}: ${status}`);
      }
      await sleep(computeBackoff(retryAfter));
    } catch (error) {
      if (error instanceof Error && error.message.startsWith(`Could not download ${entry.file}:`)) {
        throw error;
      }
      if (attempt === maxAttempts) throw error;
      await sleep(computeBackoff(null));
    }
  }
  throw new Error(`Could not download ${entry.file}: exhausted retries`);
}

/** Build a regular JAR containing every class file from the linked JDK's modules. */
export function buildJdkApiJar(jdkImage, jdkModules) {
  const release = readFileSync(join(jdkImage, 'release'), 'utf8');
  const modules = release
    .match(/^MODULES="([^"]+)"/m)?.[1]
    .split(/\s+/)
    .filter(Boolean);
  if (!modules?.length) throw new Error('Linked JDK module list is missing');
  const api = {};
  for (const module of modules) {
    const bytes = readFileSync(join(jdkModules, `${module}.jmod`));
    for (const [name, data] of Object.entries(unzipSync(bytes.subarray(4)))) {
      if (
        name.startsWith('classes/') &&
        name.endsWith('.class') &&
        name !== 'classes/module-info.class'
      )
        api[name.slice('classes/'.length)] = [data, { mtime: ARCHIVE_MTIME }];
    }
  }
  return zipSync(api);
}

/** Build from a fully resolved lock; browsers never resolve Maven dependencies. */
export async function buildLanguages(root, javaHome, asset, jdkImage, jdkModules) {
  const cache = process.env.PLAYGROUND_LANGUAGE_CACHE ?? join(homedir(), '.ristretto', 'languages');
  mkdirSync(cache, { recursive: true });
  const manifest = {};
  const notices = [];
  const jdkApiArchives = new Map();
  for (const [target, definition] of Object.entries(languages)) {
    const directory = join(root, 'target', `playground-language-${target}`);
    rmSync(directory, { recursive: true, force: true });
    mkdirSync(directory, { recursive: true });
    const jars = [];
    const files = {};
    for (const entry of definition.artifacts) {
      const cached = join(cache, `${entry.sha256}.jar`);
      let bytes = existsSync(cached) ? readFileSync(cached) : undefined;
      const hash = (data) => createHash('sha256').update(data).digest('hex');
      if (!bytes || hash(bytes) !== entry.sha256) {
        bytes = await fetchArtifactBytes(entry);
        if (hash(bytes) !== entry.sha256) throw new Error(`Checksum mismatch: ${entry.file}`);
        writeFileSync(cached, bytes);
      }
      const path = join(directory, entry.file);
      writeFileSync(path, bytes);
      jars.push(path);
      files[entry.file] = [new Uint8Array(bytes), { mtime: ARCHIVE_MTIME }];
      notices.push(`\n=== ${entry.file} ===\nSource: ${entry.url}`);
      for (const [name, data] of Object.entries(unzipSync(bytes))) {
        if (/(^|\/)(license|notice|copying|epl)([._-]|$)/i.test(name) && data.length)
          notices.push(`--- ${name} ---\n${Buffer.from(data).toString('utf8')}`);
      }
    }
    let jdkApiArchive;
    if (target === 'kotlin') {
      // Give the embedded compiler a regular classpath view of the exact linked JDK.
      // Package jdk-api.jar separately so every archive stays well under GitHub Pages'
      // 100 MiB file cap and caches independently across Kotlin upgrades.
      let cachedApi = jdkApiArchives.get(definition.javaVersion);
      if (!cachedApi) {
        const jarBytes = buildJdkApiJar(jdkImage, jdkModules);
        const archive = asset(
          `jdk-${definition.javaVersion}-api.zip`,
          zipSync({ 'jdk-api.jar': [jarBytes, { mtime: ARCHIVE_MTIME }] }, { level: 6 }),
        );
        cachedApi = { jarBytes, archive };
        jdkApiArchives.set(definition.javaVersion, cachedApi);
      }
      const path = join(directory, 'jdk-api.jar');
      writeFileSync(path, cachedApi.jarBytes);
      jars.push(path);
      jdkApiArchive = cachedApi.archive;
    }
    const classes = join(directory, 'bridge');
    mkdirSync(classes);
    const bridge = join(root, 'web', 'runner', 'java', 'scripts');
    const classpath = jars.join(delimiter);
    const run = (command, args) =>
      execFileSync(join(javaHome, 'bin', command), args, { stdio: 'inherit' });
    if (target === 'kotlin') {
      run('java', [
        '-cp',
        classpath,
        'org.jetbrains.kotlin.cli.jvm.K2JVMCompiler',
        '-no-stdlib',
        '-no-reflect',
        '-jvm-target',
        '17',
        '-classpath',
        classpath,
        '-d',
        classes,
        join(bridge, 'KotlinScript.kt'),
      ]);
    } else {
      const name = target.startsWith('scala')
        ? 'ScalaScript'
        : target === 'groovy'
          ? 'GroovyScript'
          : 'ClojureScript';
      run('javac', [
        '--release',
        '17',
        '-cp',
        classpath,
        '-d',
        classes,
        join(bridge, `${name}.java`),
      ]);
    }
    const bridgeFiles = {};
    function collect(path, prefix = '') {
      for (const entry of readdirSync(path, { withFileTypes: true })) {
        const name = prefix + entry.name;
        if (entry.isDirectory()) collect(join(path, entry.name), name + '/');
        else
          bridgeFiles[name] = [
            new Uint8Array(readFileSync(join(path, entry.name))),
            { mtime: ARCHIVE_MTIME },
          ];
      }
    }
    collect(classes);
    files['browser-script.jar'] = [zipSync(bridgeFiles), { mtime: ARCHIVE_MTIME }];
    writeFileSync(join(directory, 'browser-script.jar'), files['browser-script.jar'][0]);
    const archives = [asset(`${target}.zip`, zipSync(files, { level: 6 }))];
    if (jdkApiArchive) archives.push(jdkApiArchive);
    manifest[target] = {
      version: definition.version,
      javaVersion: definition.javaVersion,
      archives,
    };
  }
  return { manifest, notices };
}
