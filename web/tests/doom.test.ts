import assert from 'node:assert/strict';
import { test } from 'node:test';
import { DOOM_LAUNCH_CONFIG } from '../doom/config.ts';
import { JAVA_25 } from '../shared/protocol.ts';

test('DOOM sibling app launches JPC x86 emulator with --doom on Java 25', () => {
  assert.equal(DOOM_LAUNCH_CONFIG.javaVersion, JAVA_25);
  assert.equal(DOOM_LAUNCH_CONFIG.kind, 'jar');
  assert.equal(DOOM_LAUNCH_CONFIG.mainClass, 'org.ristretto.jpc.RistrettoJpcLauncher');
  assert.deepEqual(DOOM_LAUNCH_CONFIG.args, ['--doom']);
  assert.deepEqual(DOOM_LAUNCH_CONFIG.runtimeApp, {
    id: 'jpc',
    filename: 'jpc.jar',
    label: 'JPC x86 Emulator',
  });
});
