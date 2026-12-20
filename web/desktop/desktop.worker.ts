import { createDesktopEngine } from '../shared/engine';
import { loadAppAsset, loadRuntime } from '../shared/runtime';
import type { JavaVersion } from '../shared/protocol';

type StagedFile = { path: string; bytes: Uint8Array };

type LaunchCommand = {
  type: 'launch';
  launchId: number;
  javaVersion: JavaVersion;
  kind: 'swing' | 'awt' | 'applet' | 'jnlp' | 'jar';
  mainClass: string;
  args?: string[];
  entryFile?: string;
  runtimeApp?: { id: string; filename: string; label: string };
  viewportWidth: number;
  viewportHeight: number;
  allowRemoteFetch: boolean;
  trustAll: boolean;
  files: StagedFile[];
  remoteUrl?: string;
};

type WorkerCommand =
  LaunchCommand | { type: 'event'; eventJson: string } | { type: 'stop'; launchId?: number };

type PendingControl = { type: 'stop'; launchId?: number } | { type: 'launch'; msg: LaunchCommand };

let engine: Awaited<ReturnType<typeof createDesktopEngine>> | null = null;
let loadedVersion: JavaVersion | null = null;
let currentLaunchId = 0;
let polling = false;
let busy = false;
let pendingControl: PendingControl | null = null;
let pendingEvents: string[] = [];
let lastMouseMoveKey: string | null = null;
let activeBurstUntil = 0;
let hasSeenVisibleWindow = false;
let hasPaintedFrame = false;
let pollTimer: ReturnType<typeof setTimeout> | null = null;
let tickScheduled = false;
const tickChannel = new MessageChannel();

tickChannel.port1.onmessage = () => {
  tickScheduled = false;
  void step();
};

function clearPollTimer() {
  if (pollTimer !== null) {
    clearTimeout(pollTimer);
    pollTimer = null;
  }
}

function kickImmediate() {
  clearPollTimer();
  if (!tickScheduled) {
    tickScheduled = true;
    tickChannel.port2.postMessage(null);
  }
}

function scheduleNextPoll(immediate: boolean) {
  if (!polling || pendingControl !== null) return;
  if (immediate) {
    kickImmediate();
  } else if (pollTimer === null && !tickScheduled) {
    pollTimer = setTimeout(() => {
      pollTimer = null;
      void step();
    }, 16);
  }
}

function resetEngineIfTrapped(err: unknown) {
  const msg = err instanceof Error ? err.message : String(err);
  if (
    msg.includes('wasm trap') ||
    msg.includes('cannot enter') ||
    msg.includes('unreachable') ||
    msg.includes('RuntimeError')
  ) {
    engine = null;
    loadedVersion = null;
  }
}

function enqueueInputEvent(eventJson: string) {
  // Coalesce consecutive MouseMoved events for the same window so fast pointer sweeps
  // never queue a backlog of redundant events into the cooperative WASI event loop.
  if (eventJson.includes('"type":"MouseMoved"')) {
    const winMatch = /"window":(\d+)/.exec(eventJson);
    const key = winMatch ? winMatch[1] : '';
    if (lastMouseMoveKey === key && pendingEvents.length > 0) {
      pendingEvents[pendingEvents.length - 1] = eventJson;
      return;
    }
    lastMouseMoveKey = key;
  } else {
    lastMouseMoveKey = null;
  }
  if (pendingEvents.length >= 256) {
    pendingEvents.shift();
  }
  pendingEvents.push(eventJson);
}

async function fetchRemoteFiles(remoteUrl: string): Promise<StagedFile[]> {
  const resp = await fetch(remoteUrl);
  if (!resp.ok) {
    throw new Error(`Remote fetch failed (${resp.status}) for ${remoteUrl}`);
  }
  const bytes = new Uint8Array(await resp.arrayBuffer());
  const urlObj = new URL(remoteUrl);
  const name = urlObj.pathname.split('/').pop() || 'remote.jnlp';
  const staged: StagedFile[] = [{ path: name, bytes }];

  // If this is a .jnlp or .html file, pre-fetch referenced relative/absolute JARs via CORS fetch
  const text = new TextDecoder().decode(bytes);
  const jarMatches = [...text.matchAll(/(?:href|archive)\s*=\s*["']([^"']+\.jar)["']/gi)];
  for (const m of jarMatches) {
    const rawHref = m[1];
    try {
      const resolved = new URL(rawHref, remoteUrl);
      const jarResp = await fetch(resolved.href);
      if (jarResp.ok) {
        const jarBytes = new Uint8Array(await jarResp.arrayBuffer());
        const jarName = resolved.pathname.split('/').pop() || rawHref;
        staged.push({ path: jarName, bytes: jarBytes });
      }
    } catch {
      /* Skip unreachable optional archives */
    }
  }
  return staged;
}

async function handleLaunch(msg: LaunchCommand) {
  currentLaunchId = msg.launchId;
  try {
    if (!engine || loadedVersion !== msg.javaVersion) {
      self.postMessage({
        type: 'status',
        launchId: msg.launchId,
        text: `Loading Java ${msg.javaVersion} runtime…`,
      });
      const assets = await loadRuntime(
        msg.javaVersion,
        ({ loaded, total }) => {
          const pct = total > 0 ? Math.min(100, Math.round((loaded / total) * 100)) : 0;
          self.postMessage({
            type: 'status',
            launchId: msg.launchId,
            text: `Loading Java ${msg.javaVersion} runtime (${pct}%)…`,
          });
        },
        'java',
      );
      if (pendingControl !== null) return;
      engine = await createDesktopEngine(assets, (stream, text) => {
        self.postMessage({ type: 'console', launchId: currentLaunchId, stream, text });
      });
      loadedVersion = msg.javaVersion;
    } else {
      try {
        await engine.stop();
      } catch (err) {
        resetEngineIfTrapped(err);
        if (!engine) {
          await handleLaunch(msg);
          return;
        }
      }
    }
    if (pendingControl !== null) return;

    const filesToStage: StagedFile[] = [...msg.files];
    let entryFile = msg.entryFile;
    if (msg.runtimeApp) {
      const app = msg.runtimeApp;
      self.postMessage({
        type: 'status',
        launchId: msg.launchId,
        text: `Loading ${app.label}…`,
      });
      const bytes = await loadAppAsset(app.id, ({ loaded, total }) => {
        const pct = total > 0 ? Math.min(100, Math.round((loaded / total) * 100)) : 0;
        self.postMessage({
          type: 'status',
          launchId: msg.launchId,
          text: `Loading ${app.label} (${pct}%)…`,
        });
      });
      if (pendingControl !== null) return;
      filesToStage.push({ path: app.filename, bytes });
    }
    if (msg.remoteUrl) {
      if (!msg.allowRemoteFetch) {
        throw new Error(
          'Remote URL fetch is disabled (local-only mode). Enable "Allow remote URL fetch" first.',
        );
      }
      self.postMessage({
        type: 'status',
        launchId: msg.launchId,
        text: `Fetching ${msg.remoteUrl}…`,
      });
      const fetched = await fetchRemoteFiles(msg.remoteUrl);
      if (pendingControl !== null) return;
      filesToStage.push(...fetched);
      entryFile = entryFile ?? fetched[0]?.path;
    }

    for (const f of filesToStage) {
      if (pendingControl !== null) return;
      await engine.stageFile(f.path, f.bytes);
    }

    if (pendingControl !== null) return;
    self.postMessage({
      type: 'status',
      launchId: msg.launchId,
      text: 'Starting JVM & AWT/Swing…',
    });
    await engine.start(
      JSON.stringify({
        javaVersion: msg.javaVersion,
        kind: msg.kind,
        mainClass: msg.mainClass,
        args: msg.args ?? [],
        entryFile,
        viewportWidth: msg.viewportWidth,
        viewportHeight: msg.viewportHeight,
        allowRemoteFetch: msg.allowRemoteFetch,
        trustAll: msg.trustAll,
      }),
    );

    if (pendingControl !== null) return;
    polling = true;
    hasSeenVisibleWindow = false;
    hasPaintedFrame = false;
    activeBurstUntil = performance.now() + 2500;
    self.postMessage({ type: 'started', launchId: msg.launchId });
  } catch (err) {
    polling = false;
    resetEngineIfTrapped(err);
    self.postMessage({
      type: 'error',
      launchId: msg.launchId,
      message: err instanceof Error ? err.message : String(err),
    });
  }
}

async function step() {
  // Strictly serialize every WASI component call so JSPI never sees re-entrant entry.
  if (busy) return;
  busy = true;
  try {
    while (pendingControl !== null) {
      const ctrl = pendingControl;
      pendingControl = null;
      pendingEvents = [];
      lastMouseMoveKey = null;
      clearPollTimer();
      polling = false;

      if (ctrl.type === 'stop') {
        if (ctrl.launchId !== undefined) {
          currentLaunchId = ctrl.launchId;
        }
        if (engine) {
          try {
            await engine.stop();
          } catch (err) {
            resetEngineIfTrapped(err);
          }
        }
        self.postMessage({ type: 'stopped', launchId: ctrl.launchId });
      } else {
        await handleLaunch(ctrl.msg);
      }
    }

    if (!polling || !engine || pendingControl !== null) return;

    if (pendingEvents.length > 0) {
      const batch = pendingEvents;
      pendingEvents = [];
      lastMouseMoveKey = null;
      for (const ev of batch) {
        if (pendingControl !== null) return;
        await engine.pushEvent(ev);
      }
    }

    if (pendingControl !== null) return;
    const raw = await engine.poll();
    if (pendingControl !== null) return;

    const state = JSON.parse(raw) as {
      running: boolean;
      busy?: boolean;
      error?: string | null;
      hasFrames?: boolean;
      hasAudio?: boolean;
      windows?: unknown[];
      console?: { stream: string; text: string }[];
      hostRequests?: unknown[];
    };

    const frames = state.hasFrames !== false ? await engine.takeFrames() : [];
    if (pendingControl !== null) return;
    const audio = state.hasAudio === true ? await engine.takeAudio() : [];
    if (pendingControl !== null) return;

    const transfer: Transferable[] = [];
    const serializedFrames = frames.map((f) => {
      const copy =
        f.rgba.byteOffset === 0 && f.rgba.byteLength === f.rgba.buffer.byteLength
          ? f.rgba
          : new Uint8Array(f.rgba);
      transfer.push(copy.buffer);
      return {
        window: Number(f.window),
        windowWidth: f.windowWidth,
        windowHeight: f.windowHeight,
        x: f.x,
        y: f.y,
        width: f.width,
        height: f.height,
        rgba: copy,
      };
    });
    const serializedAudio = audio.map((a) => {
      if (a.kind === 'pcm') {
        const copy = new Float32Array(a.pcm);
        transfer.push(copy.buffer);
        return {
          kind: 'pcm' as const,
          sampleRate: a.sampleRate,
          channels: a.channels,
          pcm: copy,
        };
      }
      const copy = new Uint8Array(a.midi);
      transfer.push(copy.buffer);
      return { kind: 'midi' as const, midi: copy };
    });

    self.postMessage(
      {
        type: 'tick',
        launchId: currentLaunchId,
        running: state.running,
        error: state.error ?? null,
        windows: state.windows ?? [],
        console: state.console ?? [],
        hostRequests: state.hostRequests ?? [],
        frames: serializedFrames,
        audio: serializedAudio,
        jitStats: engine.getJitStats(),
      },
      transfer,
    );

    if (!state.running) {
      polling = false;
      clearPollTimer();
      return;
    }

    const hasVisibleWindow =
      Array.isArray(state.windows) &&
      state.windows.some(
        (w) => typeof w === 'object' && w !== null && (w as { visible?: boolean }).visible,
      );
    if (hasVisibleWindow && !hasSeenVisibleWindow) {
      hasSeenVisibleWindow = true;
      // Keep the cooperative loop running at full speed right after the window appears so
      // Swing/AWT finishes its initial layout & first paint without waiting on 16ms timers.
      activeBurstUntil = Math.max(activeBurstUntil, performance.now() + 2500);
    }
    if (serializedFrames.length > 0) {
      hasPaintedFrame = true;
      activeBurstUntil = Math.max(activeBurstUntil, performance.now() + 250);
    }
    const active =
      state.busy === true ||
      !hasVisibleWindow ||
      !hasPaintedFrame ||
      serializedFrames.length > 0 ||
      serializedAudio.length > 0 ||
      (state.console?.length ?? 0) > 0 ||
      (state.hostRequests?.length ?? 0) > 0 ||
      pendingEvents.length > 0 ||
      performance.now() < activeBurstUntil;
    scheduleNextPoll(active);
  } catch (err) {
    polling = false;
    clearPollTimer();
    resetEngineIfTrapped(err);
    self.postMessage({
      type: 'error',
      launchId: currentLaunchId,
      message: err instanceof Error ? err.message : String(err),
    });
  } finally {
    busy = false;
    if (pendingControl !== null) {
      kickImmediate();
    } else if (polling && pendingEvents.length > 0) {
      scheduleNextPoll(true);
    }
  }
}

self.onmessage = (event: MessageEvent<WorkerCommand>) => {
  const msg = event.data;
  if (msg.type === 'event') {
    if (polling && pendingControl === null) {
      enqueueInputEvent(msg.eventJson);
      activeBurstUntil = performance.now() + 500;
      if (!busy) {
        scheduleNextPoll(true);
      }
    }
    return;
  }
  if (msg.type === 'stop') {
    polling = false;
    pendingEvents = [];
    lastMouseMoveKey = null;
    pendingControl = { type: 'stop', launchId: msg.launchId };
    clearPollTimer();
    kickImmediate();
    return;
  }
  if (msg.type === 'launch') {
    polling = false;
    pendingEvents = [];
    lastMouseMoveKey = null;
    pendingControl = { type: 'launch', msg };
    clearPollTimer();
    kickImmediate();
  }
};
