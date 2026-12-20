import '../shared/style.css';
import './style.css';
import { initializeAppearance } from '../shared/appearance';
import { initializeSiteHeader, siteHeader } from '../shared/site-header';
import type { JavaVersion } from '../shared/protocol';
import { DesktopAudioHost } from './audio-host';
import { DesktopCanvasHost, type FramePatch, type WindowMeta } from './canvas-host';
import { DESKTOP_PRESETS, type DesktopPreset } from './presets';

const encoder = new TextEncoder();
const decoder = new TextDecoder();

/** Extracts `package foo.bar;` from a Java source file, ignoring block and line comments. */
function extractJavaPackage(source: string): string {
  const stripped = source.replace(/\/\*[\s\S]*?\*\//g, ' ').replace(/\/\/[^\n]*/g, ' ');
  const match = /\bpackage\s+([A-Za-z_$][\w$]*(?:\.[A-Za-z_$][\w$]*)*)\s*;/.exec(stripped);
  return match ? match[1] : '';
}

declare global {
  interface Window {
    __ristrettoLiveConnect?: (n: number) => string;
  }
}

const app = document.querySelector<HTMLDivElement>('#app')!;
app.innerHTML = `
  <div class="desktop-shell">
    ${siteHeader('desktop')}
    <div class="desktop-toolbar" role="toolbar" aria-label="Desktop controls">
      <div class="desktop-toolbar-group">
        <label for="preset-select">App</label>
        <select id="preset-select" aria-label="Select preset">
          ${DESKTOP_PRESETS.map((p) => `<option value="${p.id}">${p.label}</option>`).join('')}
        </select>
      </div>
      <div class="desktop-toolbar-group">
        <label for="java-version">Java</label>
        <select id="java-version" aria-label="Java version">
          <option value="25" selected>Java 25</option>
          <option value="21">Java 21</option>
          <option value="17">Java 17</option>
          <option value="11">Java 11</option>
          <option value="8">Java 8</option>
        </select>
      </div>
      <div class="desktop-toolbar-group">
        <button id="run-btn" class="primary" type="button">Launch</button>
        <button id="stop-btn" class="danger" type="button" disabled>Stop</button>
      </div>
      <div class="desktop-toolbar-group">
        <input id="file-upload" type="file" multiple accept=".jar,.jnlp,.html,.htm,.java" hidden />
        <button id="upload-btn" type="button">Open File…</button>
      </div>
      <div class="desktop-toolbar-group">
        <label class="remote-toggle" title="Off by default so your code stays strictly on your device">
          <input id="remote-fetch-toggle" type="checkbox" />
          <span>Allow remote URL fetch</span>
        </label>
        <input id="remote-url-input" type="url" placeholder="https://…/app.jnlp" hidden />
      </div>
      <span id="desktop-status" class="desktop-status" role="status">Ready (local-only)</span>
    </div>

    <div id="stage-wrap" class="desktop-stage-wrap">
      <div id="desktop-stage" class="desktop-stage" aria-label="Java desktop workspace">
        <div id="empty-hint" class="desktop-empty-hint">
          <h2>Ristretto Browser Desktop</h2>
          <p>Launch a built-in AWT, Swing, Applet, or JNLP preset—or drag &amp; drop local <code>.jar</code>, <code>.jnlp</code>, <code>.html</code>, or <code>.java</code> files here.</p>
        </div>
      </div>
      <div class="desktop-drop-overlay">Drop .jar, .jnlp, .html, or .java files to launch locally</div>
    </div>

    <div id="liveconnect-bar" class="liveconnect-bar" aria-live="polite">
      <span class="liveconnect-badge">LiveConnect JSObject:</span>
      <span id="liveconnect-output">Waiting for applet call…</span>
    </div>

    <details id="console-drawer" class="desktop-console-drawer">
      <summary>Console <span id="console-badge"></span></summary>
      <pre id="console-output" class="desktop-console-output"></pre>
    </details>
  </div>

  <div id="url-modal" class="desktop-modal-backdrop" role="dialog" aria-modal="true" aria-labelledby="url-modal-title">
    <div class="desktop-modal">
      <h3 id="url-modal-title">Open External Document</h3>
      <p id="url-modal-body"></p>
      <div class="desktop-modal-actions">
        <button id="url-modal-cancel" type="button">Cancel</button>
        <a id="url-modal-open" href="#" target="_blank" rel="noreferrer">Open Link ↗</a>
      </div>
    </div>
  </div>
`;

initializeAppearance(() => {});
initializeSiteHeader();

const presetSelect = document.querySelector<HTMLSelectElement>('#preset-select')!;
const versionSelect = document.querySelector<HTMLSelectElement>('#java-version')!;
const runBtn = document.querySelector<HTMLButtonElement>('#run-btn')!;
const stopBtn = document.querySelector<HTMLButtonElement>('#stop-btn')!;
const uploadBtn = document.querySelector<HTMLButtonElement>('#upload-btn')!;
const fileInput = document.querySelector<HTMLInputElement>('#file-upload')!;
const remoteToggle = document.querySelector<HTMLInputElement>('#remote-fetch-toggle')!;
const remoteUrlInput = document.querySelector<HTMLInputElement>('#remote-url-input')!;
const statusEl = document.querySelector<HTMLSpanElement>('#desktop-status')!;
const stageWrap = document.querySelector<HTMLDivElement>('#stage-wrap')!;
const stageEl = document.querySelector<HTMLDivElement>('#desktop-stage')!;
const emptyHint = document.querySelector<HTMLDivElement>('#empty-hint')!;
const liveConnectBar = document.querySelector<HTMLDivElement>('#liveconnect-bar')!;
const liveConnectOut = document.querySelector<HTMLSpanElement>('#liveconnect-output')!;
const consoleOut = document.querySelector<HTMLPreElement>('#console-output')!;
const consoleBadge = document.querySelector<HTMLSpanElement>('#console-badge')!;
const urlModal = document.querySelector<HTMLDivElement>('#url-modal')!;
const urlModalBody = document.querySelector<HTMLParagraphElement>('#url-modal-body')!;
const urlModalCancel = document.querySelector<HTMLButtonElement>('#url-modal-cancel')!;
const urlModalOpen = document.querySelector<HTMLAnchorElement>('#url-modal-open')!;

let liveConnectCalls = 0;
window.__ristrettoLiveConnect = (n: number) => {
  liveConnectCalls++;
  const reply = `Host JS acknowledged call #${n} (total ${liveConnectCalls})`;
  liveConnectBar.classList.add('visible');
  liveConnectOut.textContent = reply;
  return reply;
};

const audioHost = new DesktopAudioHost();
let worker: Worker | null = null;
let consoleLineCount = 0;
let uploadedFiles: { path: string; bytes: Uint8Array }[] = [];
let hadVisibleWindow = false;
let sessionPainted = false;
let activeLaunchId = 0;

const canvasHost = new DesktopCanvasHost(
  stageEl,
  (event) => {
    worker?.postMessage({ type: 'event', eventJson: JSON.stringify(event) });
  },
  () => audioHost.unlock(),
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

function ensureWorker(): Worker {
  if (!worker) {
    worker = new Worker(new URL('./desktop.worker.ts', import.meta.url), { type: 'module' });
    worker.onmessage = (e: MessageEvent) => handleWorkerMessage(e.data);
    worker.onerror = (err) => {
      setStatus(`Worker error: ${err.message}`);
      runBtn.disabled = false;
      stopBtn.disabled = true;
    };
  }
  return worker;
}

type WorkerHostRequest =
  | { type: 'OpenUrl'; url: string }
  | { type: 'DownloadFile'; filename: string; bytes: number[] }
  | { type: 'SetClipboardText'; text: string }
  | { type: 'Beep' }
  | { type: 'Notify'; caption: string; text: string }
  | { type: 'JsEval'; requestId: number; script: string };

function handleHostRequests(requests: WorkerHostRequest[]) {
  for (const req of requests) {
    switch (req.type) {
      case 'OpenUrl':
        urlModalBody.textContent = req.url;
        urlModalOpen.href = req.url;
        urlModal.classList.add('open');
        break;
      case 'DownloadFile': {
        const blob = new Blob([new Uint8Array(req.bytes)], { type: 'application/octet-stream' });
        const link = document.createElement('a');
        link.href = URL.createObjectURL(blob);
        link.download = req.filename || 'download.bin';
        link.click();
        setTimeout(() => URL.revokeObjectURL(link.href), 5000);
        break;
      }
      case 'SetClipboardText':
        void navigator.clipboard?.writeText(req.text).catch(() => {});
        break;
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
      case 'JsEval': {
        liveConnectBar.classList.add('visible');
        try {
          // Evaluate LiveConnect script in page context
          const fn = new Function(`return (${req.script});`);
          const res = fn();
          liveConnectOut.textContent = String(res ?? 'undefined');
        } catch (err) {
          liveConnectOut.textContent = `JS eval error: ${err instanceof Error ? err.message : String(err)}`;
        }
        break;
      }
    }
  }
}

function handleWorkerMessage(msg: {
  type: string;
  launchId?: number;
  text?: string;
  stream?: string;
  message?: string;
  error?: string | null;
  running?: boolean;
  windows?: WindowMeta[];
  frames?: FramePatch[];
  console?: { stream: string; text: string }[];
  hostRequests?: WorkerHostRequest[];
  audio?: (
    | { kind: 'pcm'; sampleRate: number; channels: number; pcm: Float32Array }
    | { kind: 'midi'; midi: Uint8Array }
  )[];
  jitStats?: { compiled: number; released: number; tableLength: number };
}) {
  if (msg.launchId !== undefined && msg.launchId !== activeLaunchId) {
    return;
  }
  switch (msg.type) {
    case 'status':
      if (msg.text) setStatus(msg.text);
      break;
    case 'started':
      setStatus('Compiling & starting JVM…');
      stopBtn.disabled = false;
      runBtn.disabled = false;
      break;
    case 'stopped':
      audioHost.stop();
      canvasHost.clear();
      hadVisibleWindow = false;
      sessionPainted = false;
      emptyHint.style.display = 'flex';
      stopBtn.disabled = true;
      runBtn.disabled = false;
      setStatus('Stopped');
      break;
    case 'console':
      if (msg.text) appendConsole(msg.stream ?? 'stdout', msg.text);
      break;
    case 'error':
      audioHost.stop();
      appendConsole('stderr', `${msg.message ?? 'Unknown error'}\n`);
      setStatus(`Error: ${msg.message ?? 'Launch failed'}`);
      runBtn.disabled = false;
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
      if (hasVisible) {
        hadVisibleWindow = true;
        emptyHint.style.display = 'none';
        setStatus(sessionPainted ? 'Running' : 'Painting window…');
      } else if (hadVisibleWindow && msg.running !== false) {
        emptyHint.style.display = 'flex';
        setStatus('Window closed (click Launch to restart)');
      }
      for (const patch of msg.frames ?? []) {
        canvasHost.applyFrame(patch);
        if (patch.width > 0 && patch.height > 0 && !sessionPainted) {
          sessionPainted = true;
          if (hasVisible) {
            setStatus('Running');
          }
        }
      }
      for (const line of msg.console ?? []) {
        appendConsole(line.stream, line.text);
        if (!hadVisibleWindow && line.text.includes('Compilation finished')) {
          setStatus('Booting JVM & AWT/Swing…');
        }
      }
      let pendingPcmRate = 0;
      let pendingPcmChannels = 0;
      let pendingPcmBuffers: Float32Array[] = [];
      let pendingPcmLength = 0;
      const flushPendingPcm = () => {
        if (pendingPcmBuffers.length === 0) return;
        if (pendingPcmBuffers.length === 1) {
          audioHost.playPcm(pendingPcmRate, pendingPcmChannels, pendingPcmBuffers[0]);
        } else {
          const merged = new Float32Array(pendingPcmLength);
          let offset = 0;
          for (const buf of pendingPcmBuffers) {
            merged.set(buf, offset);
            offset += buf.length;
          }
          audioHost.playPcm(pendingPcmRate, pendingPcmChannels, merged);
        }
        pendingPcmBuffers = [];
        pendingPcmLength = 0;
      };
      for (const chunk of msg.audio ?? []) {
        if (chunk.kind === 'pcm') {
          if (
            pendingPcmBuffers.length > 0 &&
            (chunk.sampleRate !== pendingPcmRate || chunk.channels !== pendingPcmChannels)
          ) {
            flushPendingPcm();
          }
          pendingPcmRate = chunk.sampleRate;
          pendingPcmChannels = chunk.channels;
          pendingPcmBuffers.push(chunk.pcm);
          pendingPcmLength += chunk.pcm.length;
        } else {
          flushPendingPcm();
          audioHost.handleMidi(chunk.midi);
        }
      }
      flushPendingPcm();
      if (msg.hostRequests?.length) {
        handleHostRequests(msg.hostRequests);
      }
      if (msg.running === false) {
        stopBtn.disabled = true;
        runBtn.disabled = false;
        const exitDetail = msg.error ?? msg.message;
        setStatus(exitDetail ? `Exited: ${exitDetail}` : 'Completed');
      }
      break;
    }
  }
}

function selectedPreset(): DesktopPreset {
  return DESKTOP_PRESETS.find((p) => p.id === presetSelect.value) ?? DESKTOP_PRESETS[0];
}

function launchActive() {
  activeLaunchId++;
  audioHost.stop();
  audioHost.unlock();
  clearConsole();
  canvasHost.clear();
  hadVisibleWindow = false;
  sessionPainted = false;
  liveConnectCalls = 0;
  liveConnectOut.textContent = 'Waiting for applet call…';
  runBtn.disabled = true;
  stopBtn.disabled = false;

  const javaVersion = Number(versionSelect.value) as JavaVersion;
  const allowRemoteFetch = remoteToggle.checked;
  const remoteUrl = allowRemoteFetch ? remoteUrlInput.value.trim() : '';
  const rect = stageEl.getBoundingClientRect();
  const viewportWidth = Math.max(640, Math.round(rect.width || 960));
  const viewportHeight = Math.max(420, Math.round(rect.height || 600));

  let kind: 'swing' | 'awt' | 'applet' | 'jnlp' | 'jar' = 'swing';
  let mainClass = '';
  let args: string[] | undefined;
  let entryFile: string | undefined;
  let runtimeApp: DesktopPreset['runtimeApp'];
  let files: { path: string; bytes: Uint8Array }[] = [];

  if (remoteUrl) {
    kind =
      remoteUrl.toLowerCase().endsWith('.html') || remoteUrl.toLowerCase().endsWith('.htm')
        ? 'applet'
        : 'jnlp';
    liveConnectBar.classList.toggle('visible', kind === 'applet');
  } else if (uploadedFiles.length > 0) {
    files = uploadedFiles;
    const jnlp = files.find((f) => f.path.toLowerCase().endsWith('.jnlp'));
    const html = files.find((f) => /\.html?$/i.test(f.path));
    const java = files.find((f) => f.path.toLowerCase().endsWith('.java'));
    if (jnlp) {
      kind = 'jnlp';
      entryFile = jnlp.path;
    } else if (html) {
      kind = 'applet';
      entryFile = html.path;
    } else if (java) {
      kind = 'swing';
      const simpleName =
        java.path
          .replace(/\.java$/i, '')
          .split('/')
          .pop() || 'Main';
      const pkg = extractJavaPackage(decoder.decode(java.bytes));
      mainClass = pkg ? `${pkg}.${simpleName}` : simpleName;
      files = files.map((f) => {
        if (!f.path.toLowerCase().endsWith('.java') || f.path.includes('/')) {
          return f;
        }
        const fPkg = extractJavaPackage(decoder.decode(f.bytes));
        return fPkg ? { path: `${fPkg.replace(/\./g, '/')}/${f.path}`, bytes: f.bytes } : f;
      });
    } else {
      kind = 'jar';
    }
    liveConnectBar.classList.toggle('visible', kind === 'applet');
  } else {
    const preset = selectedPreset();
    kind = preset.kind;
    mainClass = preset.mainClass;
    args = preset.args;
    entryFile = preset.entryFile;
    runtimeApp = preset.runtimeApp;
    files = preset.files.map((f) => ({ path: f.path, bytes: encoder.encode(f.content) }));
    liveConnectBar.classList.toggle('visible', preset.kind === 'applet');
  }

  ensureWorker().postMessage({
    type: 'launch',
    launchId: activeLaunchId,
    javaVersion,
    kind,
    mainClass,
    args,
    entryFile,
    runtimeApp,
    viewportWidth,
    viewportHeight,
    allowRemoteFetch,
    trustAll: false,
    files,
    remoteUrl: remoteUrl || undefined,
  });
}

runBtn.addEventListener('click', () => {
  uploadedFiles = [];
  launchActive();
});

stopBtn.addEventListener('click', () => {
  activeLaunchId++;
  worker?.postMessage({ type: 'stop', launchId: activeLaunchId });
});

remoteToggle.addEventListener('change', () => {
  const enabled = remoteToggle.checked;
  remoteUrlInput.hidden = !enabled;
  setStatus(enabled ? 'Remote CORS URL fetch enabled (opt-in)' : 'Ready (local-only)');
});

uploadBtn.addEventListener('click', () => fileInput.click());

async function loadDroppedFiles(list: FileList) {
  const loaded: { path: string; bytes: Uint8Array }[] = [];
  for (const file of Array.from(list)) {
    const buf = await file.arrayBuffer();
    loaded.push({ path: file.name, bytes: new Uint8Array(buf) });
  }
  if (loaded.length > 0) {
    uploadedFiles = loaded;
    setStatus(`Loaded ${loaded.map((f) => f.path).join(', ')}`);
    launchActive();
  }
}

fileInput.addEventListener('change', () => {
  if (fileInput.files && fileInput.files.length > 0) {
    void loadDroppedFiles(fileInput.files);
    fileInput.value = '';
  }
});

stageWrap.addEventListener('dragover', (e) => {
  e.preventDefault();
  stageWrap.classList.add('drag-active');
});

stageWrap.addEventListener('dragleave', (e) => {
  if (e.target === stageWrap) stageWrap.classList.remove('drag-active');
});

stageWrap.addEventListener('drop', (e) => {
  e.preventDefault();
  stageWrap.classList.remove('drag-active');
  if (e.dataTransfer?.files?.length) {
    void loadDroppedFiles(e.dataTransfer.files);
  }
});

urlModalCancel.addEventListener('click', () => urlModal.classList.remove('open'));
urlModalOpen.addEventListener('click', () => urlModal.classList.remove('open'));

// Allow URL ?preset=swingset|awt-classic|applet-liveconnect|jnlp-webstart|jpc-freedos|jpc-linux|jpc-doom&autorun=1
const params = new URLSearchParams(location.search);
const presetParam = params.get('preset');
if (presetParam && DESKTOP_PRESETS.some((p) => p.id === presetParam)) {
  presetSelect.value = presetParam;
}
if (params.get('autorun') === '1') {
  launchActive();
}
