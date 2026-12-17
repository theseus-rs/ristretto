import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  EventDecoder,
  isJavaCompiler,
  isWorkerReadyMessage,
  sendWhenWorkerReady,
  shouldKeepWorker,
  type Event,
  type WorkerLike,
} from '../shared/protocol.ts';

test('decodes fragmented records and UTF-8 independently across stdout and stderr', () => {
  const events: Event[] = [];
  const decoder = new EventDecoder((event) => events.push(event));
  const data = [
    { id: 1, type: 'output', stream: 'stdout', bytes: [0xe2] },
    { id: 1, type: 'output', stream: 'stderr', bytes: [65] },
    { id: 1, type: 'output', stream: 'stdout', bytes: [0x98, 0x95] },
    { id: 1, type: 'done' },
  ]
    .map((event) => JSON.stringify(event) + '\n')
    .join('');
  for (const byte of new TextEncoder().encode(data)) decoder.push(new Uint8Array([byte]));
  assert.deepEqual(events, [
    { id: 1, type: 'output', stream: 'stderr', text: 'A' },
    { id: 1, type: 'output', stream: 'stdout', text: '☕' },
    { id: 1, type: 'done' },
  ]);
});

test('flushes incomplete output at termination instead of losing it', () => {
  const events: Event[] = [];
  const decoder = new EventDecoder((event) => events.push(event));
  decoder.push(
    new TextEncoder().encode(
      '{"id":2,"type":"output","stream":"stdout","bytes":[226]}\n{"id":2,"type":"error","message":"stopped"}\n',
    ),
  );
  assert.deepEqual(events, [
    { id: 2, type: 'output', stream: 'stdout', text: '�' },
    { id: 2, type: 'error', message: 'stopped' },
  ]);
});

test('preserves an already reported failure after flushing its output', () => {
  const events: Event[] = [];
  const decoder = new EventDecoder((event) => events.push(event));
  const failure: Event = { id: 2, type: 'error', message: 'fallback', reported: true };
  for (const event of [{ id: 2, type: 'output', stream: 'stderr', bytes: [0xe2] }, failure])
    decoder.push(new TextEncoder().encode(JSON.stringify(event) + '\n'));
  assert.deepEqual(events, [{ id: 2, type: 'output', stream: 'stderr', text: '�' }, failure]);
});

test('flushes each shell response before accepting output for the next request', () => {
  const events: Event[] = [];
  const decoder = new EventDecoder((event) => events.push(event));
  const ready = { id: 1, type: 'ready', continuation: false, closed: false, reset: false };
  const completions = { id: 2, type: 'completions', anchor: 0, suggestions: ['counter'] };
  for (const event of [
    { id: 1, type: 'output', stream: 'stdout', bytes: [0xe2] },
    ready,
    { id: 2, type: 'output', stream: 'stderr', bytes: [0xe2] },
    completions,
    { id: 3, type: 'output', stream: 'stdout', bytes: [65] },
  ])
    decoder.push(new TextEncoder().encode(JSON.stringify(event) + '\n'));
  assert.deepEqual(events, [
    { id: 1, type: 'output', stream: 'stdout', text: '�' },
    ready,
    { id: 2, type: 'output', stream: 'stderr', text: '�' },
    completions,
    { id: 3, type: 'output', stream: 'stdout', text: 'A' },
  ]);
});

test('discards warm Java workers after fatal traps, host exits, or shutdown errors', () => {
  assert.equal(shouldKeepWorker('java', { id: 1, type: 'done' }), true);
  assert.equal(shouldKeepWorker('java', { id: 1, type: 'done', exitCode: 0 }), true);
  assert.equal(shouldKeepWorker('java', { id: 1, type: 'done', exitCode: 0, fatal: true }), false);
  assert.equal(shouldKeepWorker('kotlin', { id: 1, type: 'done' }), false);

  assert.equal(
    shouldKeepWorker('java', {
      id: 2,
      type: 'error',
      message: 'Compilation failed',
      reported: true,
    }),
    true,
  );
  assert.equal(
    shouldKeepWorker('java', {
      id: 2,
      type: 'error',
      message: 'Java exited unsuccessfully (code 7).',
      reported: false,
    }),
    true,
  );
  assert.equal(
    shouldKeepWorker('java', {
      id: 3,
      type: 'error',
      message: 'unreachable',
      fatal: true,
    }),
    false,
  );
  for (const message of [
    'Output exceeded 1 MiB; session stopped.',
    'A Java request is already running.',
    'Missing Java runtime assets. Restart the session.',
    'Java session stopped. Restart the session.',
    'Java exited without a result.',
  ]) {
    assert.equal(shouldKeepWorker('java', { id: 4, type: 'error', message }), false);
  }
});

test('passes through compiled jar archive events intact', () => {
  const events: Event[] = [];
  const decoder = new EventDecoder((event) => events.push(event));
  const jarEvent: Event = {
    id: 7,
    type: 'jar',
    filename: 'Main.jar',
    size: 4,
    entries: ['META-INF/', 'META-INF/MANIFEST.MF', 'Main.class'],
    base64: 'UEsDBA==',
  };
  decoder.push(
    new TextEncoder().encode(
      `${JSON.stringify(jarEvent)}\n${JSON.stringify({ id: 7, type: 'done' })}\n`,
    ),
  );
  assert.deepEqual(events, [jarEvent, { id: 7, type: 'done' }]);
});

test('decodes jdeps dependency analysis events', () => {
  const events: Event[] = [];
  const decoder = new EventDecoder((event) => events.push(event));
  const dependencies: Event = {
    id: 4,
    type: 'dependencies',
    summary: 'playground -> java.base\n',
    modules: ['java.base'],
    classes: [
      {
        name: 'example.Main',
        package: 'example',
        dependencies: [
          {
            target: 'java.lang.Object',
            package: 'java.lang',
            location: 'java.base',
            jdkInternal: false,
            missing: false,
          },
        ],
      },
    ],
    jdkInternals: [],
  };
  decoder.push(new TextEncoder().encode(JSON.stringify(dependencies) + '\n'));
  assert.deepEqual(events, [dependencies]);
});

test('validates Java compiler backend identifiers', () => {
  assert.equal(isJavaCompiler('ristretto'), true);
  assert.equal(isJavaCompiler('openjdk'), true);
  assert.equal(isJavaCompiler('javac'), false);
  assert.equal(isJavaCompiler(undefined), false);
});

test('waits for worker-ready before posting the initial payload', () => {
  assert.equal(isWorkerReadyMessage({ type: 'worker-ready' }), true);
  assert.equal(isWorkerReadyMessage({ type: 'done', id: 1 }), false);
  assert.equal(isWorkerReadyMessage(null), false);

  const posted: unknown[] = [];
  const received: Event[] = [];
  const fakeWorker: WorkerLike = {
    onmessage: null,
    postMessage(message: unknown) {
      posted.push(message);
    },
  };
  sendWhenWorkerReady(fakeWorker, { request: { id: 1 } }, ({ data }) => received.push(data));
  assert.deepEqual(posted, []);

  fakeWorker.onmessage?.({ data: { type: 'worker-ready' } } as MessageEvent);
  assert.deepEqual(posted, [{ request: { id: 1 } }]);
  assert.deepEqual(received, []);

  const doneEvent: Event = { id: 1, type: 'done' };
  fakeWorker.onmessage?.({ data: doneEvent } as MessageEvent);
  assert.deepEqual(received, [doneEvent]);
});

test('skips posting the initial payload when cancelled before worker-ready', () => {
  const posted: unknown[] = [];
  let active = true;
  const fakeWorker: WorkerLike = {
    onmessage: null,
    postMessage(message: unknown) {
      posted.push(message);
    },
  };
  sendWhenWorkerReady(
    fakeWorker,
    { request: { id: 2 } },
    () => {},
    () => active,
  );
  active = false;
  fakeWorker.onmessage?.({ data: { type: 'worker-ready' } } as MessageEvent);
  assert.deepEqual(posted, []);
});

test('forwards postMessage errors to onError after worker-ready', () => {
  const errors: unknown[] = [];
  const boom = new Error('clone failed');
  const fakeWorker: WorkerLike = {
    onmessage: null,
    postMessage() {
      throw boom;
    },
  };
  sendWhenWorkerReady(
    fakeWorker,
    { request: { id: 3 } },
    () => {},
    () => true,
    (error) => errors.push(error),
  );
  fakeWorker.onmessage?.({ data: { type: 'worker-ready' } } as MessageEvent);
  assert.deepEqual(errors, [boom]);
});
