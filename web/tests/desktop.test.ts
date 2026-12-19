import assert from 'node:assert/strict';
import { test } from 'node:test';
import { DESKTOP_PRESETS } from '../desktop/presets.ts';

test('desktop presets include SwingSet, AWT Classic, Applet + LiveConnect, JNLP Web Start, JPC FreeDOS, and DOOM Shareware', () => {
  const ids = DESKTOP_PRESETS.map((p) => p.id);
  assert.deepEqual(ids, [
    'swingset',
    'awt-classic',
    'applet-liveconnect',
    'jnlp-webstart',
    'jpc-dos',
    'jpc-doom',
  ]);

  for (const preset of DESKTOP_PRESETS) {
    assert.ok(preset.label.length > 0);
    assert.ok(preset.files.length > 0 || preset.runtimeApp !== undefined);
    for (const file of preset.files) {
      assert.ok(file.path.length > 0);
      assert.ok(file.content.trim().length > 0);
    }
  }

  const applet = DESKTOP_PRESETS.find((p) => p.id === 'applet-liveconnect')!;
  assert.equal(applet.kind, 'applet');
  assert.equal(applet.entryFile, 'applet.html');
  assert.ok(applet.files.some((f) => f.path === 'applet.html' && f.content.includes('<applet')));
  assert.ok(applet.files.some((f) => f.content.includes('netscape.javascript.JSObject')));

  const jnlp = DESKTOP_PRESETS.find((p) => p.id === 'jnlp-webstart')!;
  assert.equal(jnlp.kind, 'jnlp');
  assert.equal(jnlp.entryFile, 'app.jnlp');
  assert.ok(jnlp.files.some((f) => f.path === 'app.jnlp' && f.content.includes('<jnlp')));
  assert.ok(jnlp.files.some((f) => f.content.includes('javax.jnlp')));

  const jpcDos = DESKTOP_PRESETS.find((p) => p.id === 'jpc-dos')!;
  assert.equal(jpcDos.kind, 'jar');
  assert.equal(jpcDos.mainClass, 'org.ristretto.jpc.RistrettoJpcLauncher');
  assert.equal(jpcDos.runtimeApp?.id, 'jpc');

  const jpcDoom = DESKTOP_PRESETS.find((p) => p.id === 'jpc-doom')!;
  assert.equal(jpcDoom.kind, 'jar');
  assert.equal(jpcDoom.mainClass, 'org.ristretto.jpc.RistrettoJpcLauncher');
  assert.deepEqual(jpcDoom.args, ['--doom']);
  assert.equal(jpcDoom.runtimeApp?.id, 'jpc');
});
