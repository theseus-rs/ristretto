import '../shared/style.css';
import './style.css';
import { initializeAppearance } from '../shared/appearance';
import { DesktopAudioHost } from '../shared/audio-host';
import { DesktopCanvasHost } from '../shared/canvas-host';
import type { GuiHostRequest, GuiWorkerMessage } from '../shared/gui-protocol';
import { initializeSiteHeader, siteHeader } from '../shared/site-header';
import { DOOM_LAUNCH_CONFIG } from './config';

const app = document.querySelector<HTMLDivElement>('#app')!;
app.innerHTML = `
  <div class="doom-shell">
    ${siteHeader('doom')}
    <div class="doom-toolbar" role="toolbar" aria-label="DOOM controls">
      <div class="doom-toolbar-group">
        <button id="restart-btn" class="primary" type="button">Restart</button>
        <button id="stop-btn" class="danger" type="button" disabled>Stop</button>
        <button id="mute-btn" type="button" aria-pressed="false">Sound: On</button>
        <button id="fullscreen-btn" type="button">Fullscreen</button>
      </div>
      <div class="doom-toolbar-meta">
        <span id="doom-speed" class="doom-speed" hidden></span>
        <span id="doom-status" class="doom-status" role="status" aria-live="polite">Starting DOOM…</span>
      </div>
    </div>

    <div id="stage-wrap" class="doom-stage-wrap">
      <div id="doom-stage" class="doom-stage" aria-label="DOOM game viewport">
        <div id="empty-hint" class="doom-empty-hint">
          <h2>DOOM Shareware v1.9</h2>
          <p id="hint-message">Loading Java 25 and JPC x86 Emulator in WebAssembly…</p>
          <progress id="doom-progress" max="1" value="0" aria-label="Runtime download progress"></progress>
        </div>
      </div>
    </div>

    <div class="doom-controls-bar" aria-label="Keyboard controls">
      <span class="doom-control-item"><kbd>↑ ↓ ← →</kbd> Move</span>
      <span class="doom-control-item"><kbd>Ctrl</kbd> Fire</span>
      <span class="doom-control-item"><kbd>Space</kbd> Open</span>
      <span class="doom-control-item"><kbd>Alt</kbd> + <kbd>← →</kbd> Strafe</span>
      <span class="doom-control-item"><kbd>Shift</kbd> Run</span>
      <span class="doom-control-item"><kbd>1–7</kbd> Weapons</span>
      <span class="doom-control-item"><kbd>Esc</kbd> Menu</span>
    </div>

    <details id="console-drawer" class="doom-console-drawer">
      <summary>Console <span id="console-badge"></span></summary>
      <pre id="console-output" class="doom-console-output"></pre>
    </details>
  </div>
`;

initializeAppearance(() => {});
initializeSiteHeader();

const restartBtn = document.querySelector<HTMLButtonElement>('#restart-btn')!;
const stopBtn = document.querySelector<HTMLButtonElement>('#stop-btn')!;
const muteBtn = document.querySelector<HTMLButtonElement>('#mute-btn')!;
const fullscreenBtn = document.querySelector<HTMLButtonElement>('#fullscreen-btn')!;
const speedEl = document.querySelector<HTMLSpanElement>('#doom-speed')!;
const statusEl = document.querySelector<HTMLSpanElement>('#doom-status')!;
const stageWrap = document.querySelector<HTMLDivElement>('#stage-wrap')!;
const stageEl = document.querySelector<HTMLDivElement>('#doom-stage')!;
const emptyHint = document.querySelector<HTMLDivElement>('#empty-hint')!;
const hintMessageEl = document.querySelector<HTMLParagraphElement>('#hint-message')!;
const progressEl = document.querySelector<HTMLProgressElement>('#doom-progress')!;
const consoleOut = document.querySelector<HTMLPreElement>('#console-output')!;
const consoleBadge = document.querySelector<HTMLSpanElement>('#console-badge')!;

if (!document.fullscreenEnabled) {
  fullscreenBtn.hidden = true;
}

const audioHost = new DesktopAudioHost();
let worker: Worker | null = null;
let consoleLineCount = 0;
let hadVisibleWindow = false;
let sessionPainted = false;
let doomGraphicsActive = false;
let activeLaunchId = 0;

const canvasHost = new DesktopCanvasHost(
  stageEl,
  (event) => {
    worker?.postMessage({ type: 'event', eventJson: JSON.stringify(event) });
  },
  () => audioHost.unlock(),
  { centered: true },
);

function setStatus(text: string) {
  statusEl.textContent = text;
}

function appendConsole(stream: string, text: string) {
  if (!text) return;
  consoleLineCount++;
  consoleBadge.textContent = `(${consoleLineCount})`;
  const prefix = stream === 'stderr' ? '[stderr] ' : '';
  consoleOut.textContent += `${prefix}${text}`;
  consoleOut.scrollTop = consoleOut.scrollHeight;
}

function clearConsole() {
  consoleLineCount = 0;
  consoleBadge.textContent = '';
  consoleOut.textContent = '';
}

function showOverlay(message: string, progress?: number | 'indeterminate') {
  hintMessageEl.textContent = message;
  if (progress === undefined) {
    progressEl.hidden = true;
  } else if (progress === 'indeterminate') {
    progressEl.hidden = false;
    progressEl.removeAttribute('value');
  } else {
    progressEl.hidden = false;
    progressEl.value = progress;
  }
  emptyHint.style.display = 'flex';
}

function ensureWorker(): Worker {
  if (!worker) {
    worker = new Worker(new URL('../shared/gui.worker.ts', import.meta.url), { type: 'module' });
    worker.onmessage = (e: MessageEvent<GuiWorkerMessage>) => handleWorkerMessage(e.data);
    worker.onerror = (err) => {
      audioHost.stop();
      setStatus(`Worker error: ${err.message}`);
      showOverlay(err.message || 'Worker error');
      speedEl.hidden = true;
      restartBtn.textContent = 'Retry';
      restartBtn.disabled = false;
      stopBtn.disabled = true;
    };
  }
  return worker;
}

function handleHostRequests(requests: GuiHostRequest[]) {
  for (const req of requests) {
    switch (req.type) {
      case 'Beep':
        audioHost.playPcm(
          22050,
          1,
          Float32Array.from({ length: 1600 }, (_, i) => Math.sin(i * 0.25) * 0.2),
        );
        break;
      case 'Notify':
        appendConsole('stdout', `[Notification] ${req.caption}: ${req.text}\n`);
        break;
    }
  }
}

function handleWorkerMessage(msg: GuiWorkerMessage) {
  if (msg.launchId !== undefined && msg.launchId !== activeLaunchId) {
    return;
  }
  switch (msg.type) {
    case 'status':
      if (msg.text) {
        setStatus(msg.text);
        if (!hadVisibleWindow) {
          showOverlay(msg.text, msg.progress ?? 'indeterminate');
        }
      }
      break;
    case 'started':
      setStatus('Booting FreeDOS & DOOM…');
      if (!hadVisibleWindow) {
        showOverlay('Booting FreeDOS and launching DOOM…', 'indeterminate');
      }
      stopBtn.disabled = false;
      restartBtn.disabled = false;
      break;
    case 'stopped':
      audioHost.stop();
      canvasHost.clear();
      hadVisibleWindow = false;
      sessionPainted = false;
      doomGraphicsActive = false;
      speedEl.hidden = true;
      showOverlay('Press Play to boot FreeDOS and launch Shareware DOOM v1.9 locally.');
      restartBtn.textContent = 'Play';
      restartBtn.disabled = false;
      stopBtn.disabled = true;
      setStatus('Stopped');
      break;
    case 'console':
      if (msg.text) appendConsole(msg.stream ?? 'stdout', msg.text);
      break;
    case 'error':
      audioHost.stop();
      appendConsole('stderr', `${msg.message ?? 'Unknown error'}\n`);
      setStatus(`Error: ${msg.message ?? 'Launch failed'}`);
      showOverlay(msg.message ?? 'Launch failed');
      speedEl.hidden = true;
      restartBtn.textContent = 'Retry';
      restartBtn.disabled = false;
      stopBtn.disabled = true;
      break;
    case 'tick': {
      if (msg.jitStats) {
        statusEl.dataset.jitCompiled = String(msg.jitStats.compiled);
        statusEl.dataset.jitReleased = String(msg.jitStats.released);
      }
      const windows = msg.windows ?? [];
      const hasVisible = windows.some((w) => w.visible);
      canvasHost.syncWindows(windows);
      for (const win of windows) {
        const match = /([0-9]+\.[0-9]+)\s*MHz/.exec(win.title);
        if (match) {
          speedEl.textContent = `${match[1]} MHz`;
          speedEl.hidden = false;
        }
      }
      if (hasVisible) {
        hadVisibleWindow = true;
        emptyHint.style.display = 'none';
        if (doomGraphicsActive) {
          setStatus('Running');
        } else {
          setStatus(sessionPainted ? 'Booting DOOM…' : 'Starting display…');
        }
      } else if (hadVisibleWindow && msg.running !== false) {
        speedEl.hidden = true;
        restartBtn.textContent = 'Play';
        showOverlay('DOOM window closed. Press Play to restart.');
        setStatus('Window closed');
      }
      for (const patch of msg.frames ?? []) {
        canvasHost.applyFrame(patch);
        if (patch.width > 0 && patch.height > 0 && !sessionPainted) {
          sessionPainted = true;
          if (hasVisible) {
            setStatus(doomGraphicsActive ? 'Running' : 'Booting DOOM…');
          }
        }
      }
      for (const line of msg.console ?? []) {
        appendConsole(line.stream, line.text);
        if (line.text.includes('DOOM VGA graphics active')) {
          doomGraphicsActive = true;
          if (hasVisible) {
            setStatus('Running');
          }
        }
      }
      if (msg.audio?.length) {
        audioHost.playChunks(msg.audio);
      }
      if (msg.hostRequests?.length) {
        handleHostRequests(msg.hostRequests);
      }
      if (msg.running === false) {
        stopBtn.disabled = true;
        restartBtn.textContent = 'Play';
        restartBtn.disabled = false;
        speedEl.hidden = true;
        const exitDetail = msg.error ?? msg.message;
        setStatus(exitDetail ? `Exited: ${exitDetail}` : 'Stopped');
      }
      break;
    }
  }
}

function launchDoom() {
  activeLaunchId++;
  audioHost.stop();
  audioHost.unlock();
  clearConsole();
  canvasHost.clear();
  hadVisibleWindow = false;
  sessionPainted = false;
  doomGraphicsActive = false;
  speedEl.hidden = true;
  restartBtn.textContent = 'Restart';
  restartBtn.disabled = true;
  stopBtn.disabled = false;
  setStatus('Loading Java 25 runtime…');
  showOverlay('Loading Java 25 and JPC x86 Emulator in WebAssembly…', 0);

  const rect = stageEl.getBoundingClientRect();
  const viewportWidth = Math.max(760, Math.round(rect.width || 960));
  const viewportHeight = Math.max(480, Math.round(rect.height || 600));

  ensureWorker().postMessage({
    type: 'launch',
    launchId: activeLaunchId,
    javaVersion: DOOM_LAUNCH_CONFIG.javaVersion,
    kind: DOOM_LAUNCH_CONFIG.kind,
    mainClass: DOOM_LAUNCH_CONFIG.mainClass,
    args: DOOM_LAUNCH_CONFIG.args,
    runtimeApp: DOOM_LAUNCH_CONFIG.runtimeApp,
    viewportWidth,
    viewportHeight,
    allowRemoteFetch: false,
    trustAll: false,
    files: [],
  });
}

restartBtn.addEventListener('click', () => {
  launchDoom();
});

stopBtn.addEventListener('click', () => {
  activeLaunchId++;
  worker?.postMessage({ type: 'stop', launchId: activeLaunchId });
});

function updateMuteButton() {
  const muted = audioHost.isMuted();
  muteBtn.textContent = muted ? 'Sound: Muted' : 'Sound: On';
  muteBtn.setAttribute('aria-pressed', String(muted));
}

muteBtn.addEventListener('click', () => {
  audioHost.setMuted(!audioHost.isMuted());
  updateMuteButton();
  canvasHost.focusPrimaryCanvas();
});

function updateFullscreenButton() {
  const active = document.fullscreenElement === stageWrap;
  fullscreenBtn.textContent = active ? 'Exit Fullscreen' : 'Fullscreen';
}

fullscreenBtn.addEventListener('click', () => {
  const action =
    document.fullscreenElement === stageWrap
      ? document.exitFullscreen()
      : stageWrap.requestFullscreen();
  void Promise.resolve(action).catch(() => {});
  canvasHost.focusPrimaryCanvas();
});

document.addEventListener('fullscreenchange', () => {
  updateFullscreenButton();
  canvasHost.focusPrimaryCanvas();
});

// Autoplay policies suspend Web Audio until the first user gesture; unlock automatically.
const unlockAudioOnGesture = () => {
  if (!audioHost.isMuted() && !audioHost.isRunning()) {
    audioHost.unlock();
  }
};
document.addEventListener('pointerdown', unlockAudioOnGesture);
document.addEventListener('keydown', unlockAudioOnGesture);

window.addEventListener('pagehide', () => {
  audioHost.stop();
});

// Auto-launch DOOM on page load unless explicitly opted out via ?autorun=0.
const params = new URLSearchParams(location.search);
if (params.get('autorun') === '0') {
  restartBtn.textContent = 'Play';
  restartBtn.disabled = false;
  stopBtn.disabled = true;
  setStatus('Ready');
  showOverlay('Press Play to boot FreeDOS and launch Shareware DOOM v1.9 locally.');
} else {
  launchDoom();
}
