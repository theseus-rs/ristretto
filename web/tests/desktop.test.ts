import assert from 'node:assert/strict';
import { test } from 'node:test';
import { DesktopAudioHost } from '../shared/audio-host.ts';
import { DESKTOP_PRESETS } from '../desktop/presets.ts';

test('desktop presets include SwingSet, AWT Classic, Applet + LiveConnect, JNLP Web Start, FreeDOS 1.4, and Linux', () => {
  const ids = DESKTOP_PRESETS.map((p) => p.id);
  assert.deepEqual(ids, [
    'swingset',
    'awt-classic',
    'applet-liveconnect',
    'jnlp-webstart',
    'jpc-freedos',
    'jpc-linux',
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

  const jpcFreeDos = DESKTOP_PRESETS.find((p) => p.id === 'jpc-freedos')!;
  assert.equal(jpcFreeDos.kind, 'jar');
  assert.equal(jpcFreeDos.mainClass, 'org.ristretto.jpc.RistrettoJpcLauncher');
  assert.deepEqual(jpcFreeDos.args, ['--freedos']);
  assert.equal(jpcFreeDos.runtimeApp?.id, 'jpc');

  const jpcLinux = DESKTOP_PRESETS.find((p) => p.id === 'jpc-linux')!;
  assert.equal(jpcLinux.kind, 'jar');
  assert.equal(jpcLinux.mainClass, 'org.ristretto.jpc.RistrettoJpcLauncher');
  assert.deepEqual(jpcLinux.args, ['--linux']);
  assert.equal(jpcLinux.runtimeApp?.id, 'jpc');
});

test('DesktopAudioHost schedules streaming PCM chunks, drops while suspended, and cancels on stop', () => {
  const started: number[] = [];
  const stopped: number[] = [];
  let ctxState: AudioContextState = 'suspended';
  let currentTime = 1.0;

  class FakeAudioContext {
    destination = {};
    get state() {
      return ctxState;
    }
    get currentTime() {
      return currentTime;
    }
    resume() {
      return Promise.resolve();
    }
    close() {
      return Promise.resolve();
    }
    createBuffer(channels: number, frames: number, rate: number) {
      const data = Array.from({ length: channels }, () => new Float32Array(frames));
      return {
        duration: frames / rate,
        getChannelData: (ch: number) => data[ch],
      };
    }
    createBufferSource() {
      let startAt = 0;
      return {
        buffer: null,
        onended: null as (() => void) | null,
        connect() {},
        disconnect() {},
        start(when: number) {
          startAt = when;
          started.push(when);
        },
        stop() {
          stopped.push(startAt);
        },
      };
    }
  }

  const original = globalThis.AudioContext;
  (globalThis as { AudioContext?: unknown }).AudioContext = FakeAudioContext;
  try {
    const host = new DesktopAudioHost();
    // Stereo 44100 Hz chunk of 4410 frames (100 ms)
    const pcm = new Float32Array(4410 * 2).fill(0.25);

    // While suspended, PCM chunks are dropped rather than queued behind currentTime.
    host.playPcm(44100, 2, pcm);
    assert.equal(started.length, 0);

    // Once running, all-zero silence while idle does not allocate Web Audio nodes.
    ctxState = 'running';
    host.playPcm(44100, 2, new Float32Array(4410 * 2));
    assert.equal(started.length, 0);

    // Audible chunks schedule gaplessly with a 40 ms initial jitter buffer.
    host.playPcm(44100, 2, pcm);
    host.playPcm(44100, 2, pcm);
    assert.equal(started.length, 2);
    assert.ok(Math.abs(started[0] - 1.04) < 1e-6);
    assert.ok(Math.abs(started[1] - 1.14) < 1e-6);

    // Stop cancels all scheduled sources and resets the timeline.
    host.stop();
    assert.equal(stopped.length, 2);

    currentTime = 2.0;
    host.playPcm(44100, 2, pcm);
    assert.equal(started.length, 3);
    assert.ok(Math.abs(started[2] - 2.04) < 1e-6);

    // Muting stops active audio and suppresses subsequent PCM chunks until unmuted.
    host.setMuted(true);
    assert.equal(host.isMuted(), true);
    assert.equal(stopped.length, 3);
    host.playChunks([
      { kind: 'pcm', sampleRate: 44100, channels: 2, pcm },
      { kind: 'pcm', sampleRate: 44100, channels: 2, pcm },
    ]);
    assert.equal(started.length, 3);

    // Unmuting allows playChunks to merge consecutive matching PCM chunks into one buffer.
    host.setMuted(false);
    assert.equal(host.isMuted(), false);
    host.playChunks([
      { kind: 'pcm', sampleRate: 44100, channels: 2, pcm },
      { kind: 'pcm', sampleRate: 44100, channels: 2, pcm },
    ]);
    assert.equal(started.length, 4);

    host.dispose();
  } finally {
    (globalThis as { AudioContext?: unknown }).AudioContext = original;
  }
});
