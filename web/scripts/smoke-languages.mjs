import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { availableParallelism } from 'node:os';
import { fileURLToPath } from 'node:url';
import definitions from '../languages.json' with { type: 'json' };
import { LOAD_TIMEOUT, SCRIPT_TIMEOUT } from '../shared/protocol.ts';

const CHILD_TIMEOUT_MS = LOAD_TIMEOUT + SCRIPT_TIMEOUT + 5_000;

// A parent process enforces a deadline even if synchronous WASM execution blocks Node.
if (!process.argv.includes('--child')) {
  const targets = process.argv.slice(2).length ? process.argv.slice(2) : Object.keys(definitions);
  for (const target of targets) {
    assert.ok(target in definitions, `Unknown target: ${target}`);
  }
  const configuredConcurrency = Number(process.env.SMOKE_CONCURRENCY);
  const concurrency = Math.min(
    targets.length,
    Number.isInteger(configuredConcurrency) && configuredConcurrency > 0
      ? configuredConcurrency
      : Math.min(4, Math.max(1, availableParallelism())),
  );

  function runAction(target, action) {
    return new Promise((resolve, reject) => {
      const child = spawn(
        process.execPath,
        ['--import', 'tsx', fileURLToPath(import.meta.url), target, action, '--child'],
        { stdio: ['ignore', 'pipe', 'pipe'] },
      );
      let output = '';
      child.stdout.on('data', (chunk) => {
        output += chunk;
      });
      child.stderr.on('data', (chunk) => {
        output += chunk;
      });
      const timer = setTimeout(() => {
        child.kill('SIGKILL');
        reject(new Error(`${target} ${action} timed out\n${output}`));
      }, CHILD_TIMEOUT_MS);
      child.on('error', (error) => {
        clearTimeout(timer);
        reject(error);
      });
      child.on('close', (code, signal) => {
        clearTimeout(timer);
        process.stdout.write(output);
        if (code === 0) resolve();
        else
          reject(
            new Error(`${target} ${action} failed (code=${code}, signal=${signal ?? 'none'})`),
          );
      });
    });
  }

  const queue = [...targets];
  const workers = Array.from({ length: concurrency }, async () => {
    while (queue.length > 0) {
      const target = queue.shift();
      // The playground terminates the language worker after each action.
      for (const action of ['check', 'run']) await runAction(target, action);
    }
  });
  await Promise.all(workers);
} else {
  registerHooks({
    resolve(specifier, context, next) {
      return next(
        specifier,
        specifier.startsWith('@bytecodealliance/preview2-shim') ||
          specifier.startsWith('@bytecodealliance/preview3-shim')
          ? {
              ...context,
              conditions: context.conditions.filter((condition) => condition !== 'node'),
            }
          : context,
      );
    },
  });
  const { createEngine } = await import('../shared/engine.ts');
  const { resolveRuntimeAssets } = await import('../shared/manifest.ts');
  const { examples } = await import('../playground/examples.ts');
  const { default: manifest } = await import('../generated/runtime-manifest.json', {
    with: { type: 'json' },
  });
  const target = process.argv[2];
  const javaVersion = manifest.languages[target].javaVersion;
  const assets = resolveRuntimeAssets(manifest, javaVersion, target).map(([name, entry]) => [
    name,
    new Uint8Array(readFileSync(new URL(`../public/runtime/${entry.file}`, import.meta.url))),
  ]);
  const action = process.argv[3];
  const events = [];
  const started = performance.now();
  const engine = await createEngine(assets, (event) => {
    events.push(event);
    if (event.type === 'phase' || event.type === 'error' || event.type === 'output')
      console.log(target, event);
  });
  await engine.execute({
    id: 1,
    action,
    language: target.startsWith('scala') ? 'scala' : target,
    scalaVersion: target === 'scala2' ? '2.13' : '3',
    javaVersion,
    className: 'Main',
    source: examples[target].hello.source,
  });
  assert.equal(events.at(-1)?.type, 'done', JSON.stringify(events));
  assert.deepEqual(
    events.filter((event) => event.type === 'phase').map((event) => event.phase),
    [action === 'check' ? 'checking' : 'running'],
  );
  assert.equal(
    events.filter((event) => event.type === 'checked').length,
    action === 'check' ? 1 : 0,
  );
  const output = events
    .filter((event) => event.type === 'output' && event.stream === 'stdout')
    .map((event) => event.text)
    .join('');
  if (action === 'check') assert.equal(output, '');
  else assert.match(output, /Hello, world! ☕/);
  console.log(
    `${target} ${action} passed in ${((performance.now() - started) / 1000).toFixed(2)}s`,
  );
}
