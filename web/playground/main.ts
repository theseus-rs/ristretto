import { EditorView, basicSetup } from 'codemirror';
import { keymap } from '@codemirror/view';
import { Compartment, Prec } from '@codemirror/state';
import { languageNames, languageIcons, languageSupport } from './languages';
import {
  DraftPersistence,
  MAX_EXTRA_FILES,
  restoreState,
  storageKey,
  legacyStorageKey,
} from './state';
import {
  buildEmbedHtml,
  buildShareUrl,
  decodeShareHash,
  encodeShareHash,
  parseEmbedOptions,
  type SharedState,
} from './share';
import { editorTheme } from '../shared/editor-theme';
import { siteHeader, initializeSiteHeader } from '../shared/site-header';
import { initializeAppearance, selectedTheme } from '../shared/appearance';
import { loadWorker } from '../shared/worker-client';
import { examples, examplesFor, javaSourceForVersion } from './examples';
import {
  COMPILE_TIMEOUT,
  SCRIPT_TIMEOUT,
  LOAD_TIMEOUT,
  RUN_TIMEOUT,
  JAVA_25,
  JAVA_VERSIONS,
  LANGUAGES,
  executionTarget,
  sendWhenWorkerReady,
  shouldKeepWorker,
  type BytecodeClass,
  type JavaCompiler,
  type Language,
  type ScalaVersion,
  type SourceFile,
  type JavaVersion,
  type Event,
  type Request,
} from '../shared/protocol';
import '../shared/style.css';
import { AnsiStreamParser, appendAnsiSegments } from '../shared/ansi';
import { loadRuntime } from '../shared/runtime';

const runIcon =
  '<svg viewBox="0 0 20 20" aria-hidden="true"><path d="m6 3 11 7-11 7Z" fill="currentColor"/></svg>';
const shareIcon =
  '<svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="15" cy="4.5" r="2.2"/><circle cx="5" cy="10" r="2.2"/><circle cx="15" cy="15.5" r="2.2"/><path d="M7 9l6-3.4M7 11l6 3.4"/></svg>';

const embedOptions = parseEmbedOptions(location.search);
if (embedOptions.embed) {
  document.documentElement.dataset.embed = 'true';
}

const shareMenuMarkup = `<details id="share-menu" class="share-menu"><summary aria-label="Share" title="Share link or embed">${shareIcon}<span>Share</span></summary><div class="share-popover" role="region" aria-label="Share options"><button id="copy-link" class="share-option" type="button">Copy share link</button><button id="copy-embed" class="share-option" type="button">Copy embed HTML</button><p id="share-feedback" class="share-feedback" role="status" aria-live="polite" hidden></p></div></details>`;

const app = document.querySelector<HTMLDivElement>('#app')!;
app.innerHTML = `
  ${siteHeader('playground', shareMenuMarkup)}
  <main>
    <section class="workbench" aria-label="Programming playground">
      <div class="toolbar">
        <div class="pickers"><div class="version-picker"><label for="programming-language">Language</label><span class="language-select"><img id="language-icon" class="language-icon" src="${languageIcons.java}" alt="" aria-hidden="true" /><select id="programming-language">${LANGUAGES.map((value) => `<option value="${value}">${languageNames[value]}</option>`).join('')}</select></span></div><div class="version-picker" id="scala-picker" hidden><label for="scala-version">Scala version</label><select id="scala-version"><option value="2.13">2.13</option><option value="3" selected>3</option></select></div><div class="version-picker" id="java-picker"><label for="java-version">Java version</label><select id="java-version">${JAVA_VERSIONS.map((version) => `<option value="${version}" ${version === 25 ? 'selected' : ''}>${version}</option>`).join('')}</select></div><div class="version-picker" id="compiler-picker"><label for="java-compiler">Compiler</label><select id="java-compiler"><option value="ristretto" selected>Ristretto</option><option value="openjdk">OpenJDK</option></select></div><div class="example-picker"><label for="example">Start with</label><select id="example">${Object.entries(
          examples.java,
        )
          .map(([key, example]) => `<option value="${key}">${example.title}</option>`)
          .join('')}</select></div></div>
        <div class="actions"><button id="compile" class="button secondary">Compile</button><button id="stop" class="button stop" disabled><span aria-hidden="true">■</span> Stop</button><button id="run" class="button primary">${runIcon} Run<span class="shortcut" aria-hidden="true">⌘ ↵</span></button></div>
      </div>
      <div class="panes">
        <section id="source-pane" class="source-pane" aria-label="Java source">
          <div id="file-tabs" class="file-tabs" role="tablist" aria-label="Java source files"></div>
          <div id="editor"></div>
          <div class="editor-footer"><span id="main-class-control"><label for="class-name">Main class</label><input id="class-name" value="Main" spellcheck="false" autocomplete="off" aria-describedby="main-help" /></span><span id="extra-class-control" hidden><label for="extra-class-name">File class</label><input id="extra-class-name" value="" spellcheck="false" autocomplete="off" /></span><span id="cursor">Ln 1, Col 1</span></div>
        </section>
        <section class="output-pane" aria-label="Program output">
          <div class="pane-header"><div class="output-tabs" role="tablist" aria-label="Output view"><button id="tab-console" class="output-tab active" role="tab" aria-selected="true" aria-controls="panel-console" type="button"><span class="console-prompt" aria-hidden="true">›_</span> Console</button><button id="tab-bytecode" class="output-tab" role="tab" aria-selected="false" aria-controls="panel-bytecode" type="button">Bytecode<span id="bytecode-count" class="tab-badge" hidden></span></button></div><button id="clear" class="text-button">Clear output</button></div>
          <div class="console-body">
            <div id="panel-console" class="output-panel" role="tabpanel" aria-labelledby="tab-console"><div id="empty-output"><span class="empty-icon" aria-hidden="true">›_</span><p>Hit <b>Run</b> to run your code<br />and see the output.</p><kbd>⌘ / Ctrl + Enter</kbd></div><pre id="output" aria-label="Console output" tabindex="0"></pre></div>
            <div id="panel-bytecode" class="output-panel" role="tabpanel" aria-labelledby="tab-bytecode" hidden><div id="bytecode-controls" class="bytecode-controls" hidden><label for="bytecode-class">Class</label><select id="bytecode-class"></select><span id="bytecode-size" class="bytecode-size"></span></div><div id="empty-bytecode" class="empty-bytecode"><p>Hit <b>Compile</b> or <b>Run</b> to inspect generated JVM bytecode.</p></div><pre id="bytecode-output" aria-label="Bytecode disassembly" tabindex="0"></pre></div>
          </div>
          <div class="console-footer"><span id="status" role="status" aria-live="polite" data-state="ready"><span class="status-dot"></span><span id="status-text">Ready when you are</span></span><a id="open-full-playground" class="embed-link" href="./" target="_blank" rel="noreferrer" hidden>Open in Ristretto Playground ↗</a><span id="elapsed"></span></div>
        </section>
      </div>
      <div id="loading" hidden><progress id="progress" max="1" value="0" aria-label="Runtime download"></progress><span id="loading-text">Loading Java…</span></div>
    </section>
  </main>`;

const element = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const runButton = element<HTMLButtonElement>('run');
const compileButton = element<HTMLButtonElement>('compile');
const stopButton = element<HTMLButtonElement>('stop');
const className = element<HTMLInputElement>('class-name');
const extraClassName = element<HTMLInputElement>('extra-class-name');
const examplePicker = element<HTMLSelectElement>('example');
const versionPicker = element<HTMLSelectElement>('java-version');
const compilerPicker = element<HTMLSelectElement>('java-compiler');
const languagePicker = element<HTMLSelectElement>('programming-language');
const scalaPicker = element<HTMLSelectElement>('scala-version');
const output = element<HTMLPreElement>('output');
const emptyOutput = element<HTMLDivElement>('empty-output');
const status = element<HTMLSpanElement>('status');
const statusText = element<HTMLSpanElement>('status-text');
const loading = element<HTMLDivElement>('loading');
const progress = element<HTMLProgressElement>('progress');
const elapsed = element<HTMLSpanElement>('elapsed');
const fileTabs = element<HTMLDivElement>('file-tabs');
const tabConsole = element<HTMLButtonElement>('tab-console');
const tabBytecode = element<HTMLButtonElement>('tab-bytecode');
const clearButton = element<HTMLButtonElement>('clear');
const panelConsole = element<HTMLDivElement>('panel-console');
const panelBytecode = element<HTMLDivElement>('panel-bytecode');
const bytecodeCount = element<HTMLSpanElement>('bytecode-count');
const bytecodeControls = element<HTMLDivElement>('bytecode-controls');
const bytecodeClassPicker = element<HTMLSelectElement>('bytecode-class');
const bytecodeSize = element<HTMLSpanElement>('bytecode-size');
const emptyBytecode = element<HTMLDivElement>('empty-bytecode');
const bytecodeOutput = element<HTMLPreElement>('bytecode-output');
const shareMenu = element<HTMLDetailsElement>('share-menu');
const copyLinkButton = element<HTMLButtonElement>('copy-link');
const copyEmbedButton = element<HTMLButtonElement>('copy-embed');
const shareFeedback = element<HTMLParagraphElement>('share-feedback');
const openFullPlayground = element<HTMLAnchorElement>('open-full-playground');

if (embedOptions.embed) {
  openFullPlayground.hidden = false;
}

const themeCompartment = new Compartment();
document.documentElement.dataset.theme = selectedTheme();
const languageCompartment = new Compartment();
const attributesCompartment = new Compartment();

let state = restoreState(null, null);
try {
  state = restoreState(localStorage.getItem(storageKey), localStorage.getItem(legacyStorageKey));
} catch {
  /* Storage is optional. */
}

const sharedInitial = decodeShareHash(location.hash);
const persistence = new DraftPersistence(Boolean(sharedInitial));
if (sharedInitial) {
  state.language = sharedInitial.language;
  if (sharedInitial.scalaVersion) state.scalaVersion = sharedInitial.scalaVersion;
  if (sharedInitial.javaVersion) state.javaVersion = sharedInitial.javaVersion;
  if (sharedInitial.language === 'java') {
    state.javaCompiler = sharedInitial.javaCompiler ?? 'ristretto';
  }
}

let language = state.language;
let target = executionTarget(language, state.scalaVersion);
languagePicker.value = language;
scalaPicker.value = state.scalaVersion;
versionPicker.value = String(state.javaVersion);
compilerPicker.value = state.javaCompiler;

function cloneFiles(files?: SourceFile[]): SourceFile[] {
  return files ? files.map((file) => ({ className: file.className, source: file.source })) : [];
}

function draftSource() {
  const draft = state.drafts[target];
  const source = draft?.source ?? examplesFor(target, state.javaVersion).hello.source;
  return target === 'java'
    ? javaSourceForVersion(source, draft?.example ?? 'hello', state.javaVersion)
    : source;
}

let mainSource = sharedInitial ? sharedInitial.source : draftSource();
let extraFiles: SourceFile[] =
  language === 'java'
    ? sharedInitial
      ? cloneFiles(sharedInitial.files)
      : cloneFiles(state.drafts.java?.files)
    : [];
let activeFileIndex =
  language === 'java' && !sharedInitial
    ? Math.min(state.drafts.java?.activeFile ?? 0, extraFiles.length)
    : 0;
className.value = sharedInitial?.className ?? state.drafts[target]?.className ?? 'Main';

let compiledBytecode: BytecodeClass[] = [];
let activeOutputTab: 'console' | 'bytecode' = 'console';
let syncingEditor = false;
let saveTimer: ReturnType<typeof setTimeout>;
let shareFeedbackTimer: ReturnType<typeof setTimeout>;

function currentFileSource(): string {
  return activeFileIndex === 0 ? mainSource : (extraFiles[activeFileIndex - 1]?.source ?? '');
}

function syncActiveFileFromEditor() {
  const text = editor.state.doc.toString();
  if (activeFileIndex === 0) mainSource = text;
  else if (extraFiles[activeFileIndex - 1]) extraFiles[activeFileIndex - 1].source = text;
}

function setEditorContent(text: string) {
  syncingEditor = true;
  editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: text } });
  syncingEditor = false;
}

function simpleFileName(name: string): string {
  return `${name.trim().split('.').at(-1) || 'Main'}.java`;
}

function rememberDraft() {
  syncActiveFileFromEditor();
  const entry = {
    source: mainSource,
    className: className.value,
    example: examplePicker.value,
    ...(target === 'java' && extraFiles.length > 0
      ? { files: cloneFiles(extraFiles), activeFile: activeFileIndex }
      : {}),
  };
  state.drafts[target] = entry;
}

function persist() {
  clearTimeout(saveTimer);
  if (!persistence.canPersist) return;
  rememberDraft();
  try {
    localStorage.setItem(storageKey, JSON.stringify(state));
  } catch {
    /* Storage is optional. */
  }
}

function save() {
  clearTimeout(saveTimer);
  if (!persistence.canPersist) return;
  saveTimer = setTimeout(persist, 200);
}

const editor = new EditorView({
  doc: currentFileSource(),
  extensions: [
    basicSetup,
    languageCompartment.of(languageSupport(language)),
    themeCompartment.of(editorTheme(selectedTheme())),
    Prec.highest(
      keymap.of([
        {
          key: 'Meta-Enter',
          run: () => {
            void start('run');
            return true;
          },
        },
        {
          key: 'Ctrl-Enter',
          run: () => {
            void start('run');
            return true;
          },
        },
      ]),
    ),
    attributesCompartment.of(
      EditorView.contentAttributes.of({
        'aria-label': `${languageNames[language]} source code`,
        spellcheck: 'false',
      }),
    ),
    EditorView.theme({
      '&': { height: '100%', fontSize: '14px' },
      '.cm-scroller': {
        fontFamily: '"SFMono-Regular", Consolas, "Liberation Mono", monospace',
        lineHeight: '1.85',
      },
      '.cm-content': { padding: '22px 0' },
      '.cm-lineNumbers .cm-gutterElement': { padding: '0 15px 0 18px' },
      '.cm-line': { padding: '0 22px 0 8px' },
    }),
    EditorView.updateListener.of((update) => {
      if (update.docChanged && !syncingEditor) {
        persistence.markEdited();
        syncActiveFileFromEditor();
        save();
      }
      const position = update.state.selection.main.head;
      const line = update.state.doc.lineAt(position);
      element('cursor').textContent = `Ln ${line.number}, Col ${position - line.from + 1}`;
    }),
  ],
  parent: element('editor'),
});

initializeSiteHeader();
initializeAppearance((theme) => {
  editor.dispatch({ effects: themeCompartment.reconfigure(editorTheme(theme)) });
});

function buildCurrentShareState(): SharedState {
  syncActiveFileFromEditor();
  return {
    language,
    scalaVersion: state.scalaVersion,
    javaVersion: state.javaVersion,
    javaCompiler: state.javaCompiler,
    className: className.value.trim() || 'Main',
    source: mainSource,
    files: language === 'java' && extraFiles.length > 0 ? cloneFiles(extraFiles) : undefined,
  };
}

function showShareFeedback(message: string) {
  clearTimeout(shareFeedbackTimer);
  shareFeedback.textContent = message;
  shareFeedback.hidden = false;
  shareFeedbackTimer = setTimeout(() => {
    shareFeedback.hidden = true;
  }, 2500);
}

async function copyText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    /* Fall back below. */
  }
  try {
    const area = document.createElement('textarea');
    area.value = text;
    area.setAttribute('readonly', '');
    area.style.position = 'fixed';
    area.style.opacity = '0';
    document.body.append(area);
    area.select();
    const ok = document.execCommand('copy');
    area.remove();
    return ok;
  } catch {
    return false;
  }
}

copyLinkButton.onclick = async () => {
  const shareState = buildCurrentShareState();
  const hash = encodeShareHash(shareState);
  try {
    history.replaceState(null, '', hash);
  } catch {
    /* History API may be restricted in sandboxed iframes. */
  }
  const url = buildShareUrl(location.href, shareState);
  const copied = await copyText(url);
  showShareFeedback(copied ? 'Share link copied to clipboard.' : 'Share link added to URL bar.');
};

copyEmbedButton.onclick = async () => {
  const shareState = buildCurrentShareState();
  const embedUrl = buildShareUrl(location.href, shareState, { embed: true });
  const html = buildEmbedHtml(embedUrl);
  const copied = await copyText(html);
  showShareFeedback(copied ? 'Embed HTML copied to clipboard.' : 'Could not access clipboard.');
};

openFullPlayground.addEventListener('pointerdown', () => {
  openFullPlayground.href = buildShareUrl(location.href, buildCurrentShareState());
});
openFullPlayground.addEventListener('focus', () => {
  openFullPlayground.href = buildShareUrl(location.href, buildCurrentShareState());
});

document.addEventListener('keydown', (event) => {
  if (event.key === 'Escape' && shareMenu.open) {
    shareMenu.open = false;
    shareMenu.querySelector('summary')?.focus();
  }
});
document.addEventListener('pointerdown', (event) => {
  if (event.target instanceof Node && !shareMenu.contains(event.target)) {
    shareMenu.open = false;
  }
});

function renderFileTabs() {
  const isJava = language === 'java';
  fileTabs.hidden = !isJava;
  if (!isJava) return;
  fileTabs.replaceChildren();
  const names = [className.value, ...extraFiles.map((file) => file.className)];
  names.forEach((name, index) => {
    const wrapper = document.createElement('div');
    wrapper.className = `file-tab-item${index === activeFileIndex ? ' active' : ''}`;
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'file-tab';
    button.role = 'tab';
    button.setAttribute('aria-selected', String(index === activeFileIndex));
    button.textContent = simpleFileName(name);
    button.onclick = () => selectFile(index);
    wrapper.append(button);
    if (index > 0) {
      const remove = document.createElement('button');
      remove.type = 'button';
      remove.className = 'file-tab-remove';
      remove.disabled = active;
      remove.setAttribute('aria-label', `Remove ${simpleFileName(name)}`);
      remove.textContent = '×';
      remove.onclick = () => removeExtraFile(index - 1);
      wrapper.append(remove);
    }
    fileTabs.append(wrapper);
  });
  const add = document.createElement('button');
  add.type = 'button';
  add.id = 'add-file';
  add.className = 'file-tab-add';
  add.disabled = active || extraFiles.length >= MAX_EXTRA_FILES;
  add.setAttribute('aria-label', 'Add Java file');
  add.title = 'Add Java file';
  add.textContent = '+';
  add.onclick = addExtraFile;
  fileTabs.append(add);
}

function updateClassControls() {
  const isJava = language === 'java';
  const editingExtra = isJava && activeFileIndex > 0;
  element('main-class-control').hidden = !isJava || editingExtra;
  element('extra-class-control').hidden = !editingExtra;
  className.disabled = active;
  if (editingExtra) {
    extraClassName.value = extraFiles[activeFileIndex - 1]?.className ?? '';
    extraClassName.disabled = active;
  }
}

function selectFile(index: number) {
  if (index < 0 || index > extraFiles.length) return;
  syncActiveFileFromEditor();
  activeFileIndex = index;
  setEditorContent(currentFileSource());
  updateClassControls();
  renderFileTabs();
  save();
}

function nextHelperName(): string {
  const used = new Set([
    className.value.trim(),
    ...extraFiles.map((file) => file.className.trim()),
  ]);
  if (!used.has('Helper')) return 'Helper';
  let suffix = 2;
  while (used.has(`Helper${suffix}`)) suffix++;
  return `Helper${suffix}`;
}

function addExtraFile() {
  if (active || language !== 'java' || extraFiles.length >= MAX_EXTRA_FILES) return;
  persistence.markEdited();
  syncActiveFileFromEditor();
  const next = nextHelperName();
  extraFiles.push({
    className: next,
    source: `public class ${next} {\n}\n`,
  });
  selectFile(extraFiles.length);
  editor.focus();
}

function removeExtraFile(extraIndex: number) {
  if (active || extraIndex < 0 || extraIndex >= extraFiles.length) return;
  persistence.markEdited();
  syncActiveFileFromEditor();
  extraFiles.splice(extraIndex, 1);
  if (activeFileIndex === extraIndex + 1) {
    activeFileIndex = Math.max(0, extraIndex);
  } else if (activeFileIndex > extraIndex + 1) {
    activeFileIndex -= 1;
  }
  setEditorContent(currentFileSource());
  updateClassControls();
  renderFileTabs();
  save();
}

function setOutputTab(tab: 'console' | 'bytecode') {
  activeOutputTab = tab === 'bytecode' && language === 'java' ? 'bytecode' : 'console';
  const showBytecode = activeOutputTab === 'bytecode';
  tabConsole.classList.toggle('active', !showBytecode);
  tabConsole.setAttribute('aria-selected', String(!showBytecode));
  tabBytecode.classList.toggle('active', showBytecode);
  tabBytecode.setAttribute('aria-selected', String(showBytecode));
  panelConsole.hidden = showBytecode;
  panelBytecode.hidden = !showBytecode;
  clearButton.textContent = showBytecode ? 'Clear bytecode' : 'Clear output';
}

function renderBytecodeView() {
  if (compiledBytecode.length === 0) {
    bytecodeCount.hidden = true;
    bytecodeCount.textContent = '';
    bytecodeControls.hidden = true;
    bytecodeClassPicker.replaceChildren();
    bytecodeSize.textContent = '';
    emptyBytecode.hidden = false;
    bytecodeOutput.textContent = '';
    return;
  }
  bytecodeCount.textContent = String(compiledBytecode.length);
  bytecodeCount.hidden = false;
  bytecodeControls.hidden = false;
  emptyBytecode.hidden = true;
  const previous = bytecodeClassPicker.value;
  bytecodeClassPicker.replaceChildren(
    ...compiledBytecode.map((entry) => new Option(entry.name, entry.name)),
  );
  const selected = compiledBytecode.find((entry) => entry.name === previous) ?? compiledBytecode[0];
  bytecodeClassPicker.value = selected.name;
  bytecodeSize.textContent = `${selected.size.toLocaleString()} bytes`;
  bytecodeOutput.textContent = selected.disassembly;
}

function clearBytecode() {
  compiledBytecode = [];
  renderBytecodeView();
}

tabConsole.onclick = () => setOutputTab('console');
tabBytecode.onclick = () => setOutputTab('bytecode');
bytecodeClassPicker.onchange = () => {
  const selected = compiledBytecode.find((entry) => entry.name === bytecodeClassPicker.value);
  if (!selected) return;
  bytecodeSize.textContent = `${selected.size.toLocaleString()} bytes`;
  bytecodeOutput.textContent = selected.disassembly;
};

let worker: Worker | undefined;
let workerKey: string | undefined;
let active = false;
let requestId = 0;
let activeAction: Request['action'] = 'run';
let activeLanguage: Language = language;
let watchdog: ReturnType<typeof setTimeout>;
let clock: ReturnType<typeof setInterval>;
let timingPhase: 'loading' | 'compiling' | 'checking' | 'running' | undefined;
let phaseStarted = 0;
let phaseDurations: { loading?: number; compiling?: number; checking?: number; running?: number } =
  {};
let pending: { text: string; stream: string; parseAnsi: boolean }[] = [];
let renderFrame = 0;
const ansiParsers = {
  stdout: new AnsiStreamParser(),
  stderr: new AnsiStreamParser(),
};

function terminateWorker() {
  worker?.terminate();
  worker = undefined;
  workerKey = undefined;
}

function flushOutput(finalize = false) {
  cancelAnimationFrame(renderFrame);
  renderFrame = 0;
  const nearBottom = output.scrollHeight - output.scrollTop - output.clientHeight < 80;
  for (const item of pending) {
    if (!item.text) continue;
    if (item.parseAnsi && (item.stream === 'stdout' || item.stream === 'stderr')) {
      const parser = ansiParsers[item.stream];
      const segments = parser.push(item.text);
      if (segments.length === 0) continue;
      emptyOutput.hidden = true;
      const last = output.lastElementChild;
      const container =
        last instanceof HTMLSpanElement &&
        last.className === item.stream &&
        (item.stream !== 'stderr' ||
          last.dataset.ansi === 'true' ||
          !parser.hasAnsi ||
          !last.textContent)
          ? last
          : (() => {
              const span = document.createElement('span');
              span.className = item.stream;
              output.append(span);
              return span;
            })();
      appendAnsiSegments(container, segments, parser.hasAnsi);
    } else {
      emptyOutput.hidden = true;
      const last = output.lastElementChild;
      if (
        last instanceof HTMLSpanElement &&
        last.className === item.stream &&
        last.dataset.ansi !== 'true' &&
        last.lastChild?.nodeType === Node.TEXT_NODE
      ) {
        last.lastChild.textContent += item.text;
      } else {
        const span = document.createElement('span');
        span.className = item.stream;
        span.append(document.createTextNode(item.text));
        output.append(span);
      }
    }
  }
  pending = [];
  if (finalize) {
    ansiParsers.stdout.flush();
    ansiParsers.stderr.flush();
  }
  if (nearBottom) output.scrollTop = output.scrollHeight;
}

function append(text: string, stream = 'stdout', parseAnsi = false) {
  const last = pending.at(-1);
  if (last?.stream === stream && last.parseAnsi === parseAnsi) last.text += text;
  else pending.push({ text, stream, parseAnsi });
  if (!renderFrame) renderFrame = requestAnimationFrame(() => flushOutput());
}

function clearOutput() {
  cancelAnimationFrame(renderFrame);
  renderFrame = 0;
  pending = [];
  ansiParsers.stdout.reset();
  ansiParsers.stderr.reset();
  output.replaceChildren();
  emptyOutput.hidden = false;
}

function setStatus(text: string, stateName = 'ready') {
  statusText.textContent = text;
  status.dataset.state = stateName;
}

function updateElapsed() {
  if (timingPhase) phaseDurations[timingPhase] = performance.now() - phaseStarted;
  const times: string[] = [];
  if (phaseDurations.checking !== undefined)
    times.push(`Check: ${(phaseDurations.checking / 1000).toFixed(2)}s`);
  if (phaseDurations.compiling !== undefined)
    times.push(`Compile: ${(phaseDurations.compiling / 1000).toFixed(2)}s`);
  if (phaseDurations.running !== undefined)
    times.push(`Run: ${(phaseDurations.running / 1000).toFixed(2)}s`);
  elapsed.textContent = times.length
    ? times.join(' · ')
    : phaseDurations.loading !== undefined
      ? `Loading: ${(phaseDurations.loading / 1000).toFixed(2)}s`
      : '';
}

function setTimingPhase(phase: typeof timingPhase) {
  updateElapsed();
  timingPhase = phase;
  phaseStarted = performance.now();
  updateElapsed();
}

function finish(text: string, stateName = 'ready', keepWorker = false) {
  setTimingPhase(undefined);
  if (!keepWorker) terminateWorker();
  active = false;
  clearTimeout(watchdog);
  clearInterval(clock);
  loading.hidden = true;
  runButton.disabled = compileButton.disabled = false;
  stopButton.disabled = true;
  versionPicker.disabled = compilerPicker.disabled = language !== 'java';
  languagePicker.disabled = scalaPicker.disabled = examplePicker.disabled = false;
  className.disabled = extraClassName.disabled = false;
  renderFileTabs();
  flushOutput(true);
  setStatus(text, stateName);
}

function timeout(ms: number, phase: string) {
  clearTimeout(watchdog);
  watchdog = setTimeout(() => {
    append(
      `\n${phase} exceeded ${ms / 1000} seconds. You can edit the code and try again.\n`,
      'stderr',
    );
    finish('Time limit reached', 'error', false);
  }, ms);
}

function isValidJavaClassName(name: string): boolean {
  return Boolean(name) && name.split('.').every((part) => /^[\p{L}_$][\p{L}\p{N}_$]*$/u.test(part));
}

function handleWorkerMessage({ data: event }: MessageEvent<Event>) {
  if (event.id !== requestId || !worker || !active) return;
  switch (event.type) {
    case 'phase':
      if (event.phase === 'compiling' || event.phase === 'checking' || event.phase === 'running') {
        setTimingPhase(event.phase);
        loading.hidden = true;
        const compiling = event.phase !== 'running';
        setStatus(
          event.phase === 'checking' ? 'Checking…' : compiling ? 'Compiling…' : 'Running…',
          'busy',
        );
        timeout(
          activeLanguage !== 'java' ? SCRIPT_TIMEOUT : compiling ? COMPILE_TIMEOUT : RUN_TIMEOUT,
          compiling ? 'Compilation' : 'Execution',
        );
      }
      break;
    case 'progress':
      progress.value = event.loaded / event.total;
      element('loading-text').textContent =
        `Loading ${languageNames[activeLanguage]} · ${(event.loaded / 1024 / 1024).toFixed(1)} / ${(event.total / 1024 / 1024).toFixed(1)} MiB`;
      break;
    case 'output':
      append(event.text, event.stream, true);
      break;
    case 'checked':
      setTimingPhase(undefined);
      if (activeAction === 'check')
        append(
          activeLanguage === 'clojure'
            ? 'Syntax checked. Names and execution errors are checked by Run.\n'
            : 'Script checked successfully.\n',
          'notice',
        );
      break;
    case 'compiled':
      setTimingPhase(undefined);
      if (activeAction === 'compile')
        append(
          `Compilation successful · ${event.classes} class${event.classes === 1 ? '' : 'es'} generated.\n`,
          'notice',
        );
      break;
    case 'bytecode':
      compiledBytecode = event.classes;
      renderBytecodeView();
      break;
    case 'done':
      flushOutput(true);
      if (!output.textContent && pending.length === 0)
        append('Program finished without output.\n', 'notice');
      finish(
        activeAction === 'check'
          ? activeLanguage === 'clojure'
            ? 'Syntax checked'
            : 'Checked successfully'
          : activeAction === 'compile'
            ? 'Compiled successfully'
            : event.exitCode === undefined
              ? 'Finished successfully'
              : `Exited with code ${event.exitCode}`,
        'ready',
        shouldKeepWorker(activeLanguage, event),
      );
      break;
    case 'error': {
      if (!event.reported) append(`\n${event.message}\n`, 'stderr');
      finish('Could not complete · try again', 'error', shouldKeepWorker(activeLanguage, event));
      break;
    }
  }
}

async function start(action: Request['action']) {
  if (active) return;
  syncActiveFileFromEditor();
  const name = className.value.trim();
  if (language === 'java') {
    if (!isValidJavaClassName(name)) {
      if (activeFileIndex !== 0) selectFile(0);
      className.setCustomValidity('Enter a Java class name, such as Main or example.Main.');
      className.reportValidity();
      return;
    }
    const seen = new Set<string>([name]);
    for (let index = 0; index < extraFiles.length; index++) {
      const extraName = extraFiles[index].className.trim();
      if (!isValidJavaClassName(extraName) || seen.has(extraName)) {
        selectFile(index + 1);
        extraClassName.setCustomValidity(
          seen.has(extraName)
            ? `Duplicate Java class name: ${extraName}.`
            : 'Enter a Java class name, such as Helper or example.Helper.',
        );
        extraClassName.reportValidity();
        return;
      }
      seen.add(extraName);
    }
  }
  className.setCustomValidity('');
  extraClassName.setCustomValidity('');
  clearOutput();
  if (language === 'java') clearBytecode();
  const id = ++requestId;
  activeAction = action;
  activeLanguage = language;
  const javaVersion = language === 'java' ? (Number(versionPicker.value) as JavaVersion) : 25;
  const key = `${target}:${javaVersion}`;
  const reuseWorker = language === 'java' && worker !== undefined && workerKey === key;

  languagePicker.disabled = scalaPicker.disabled = examplePicker.disabled = true;
  versionPicker.disabled = compilerPicker.disabled = true;
  className.disabled = extraClassName.disabled = true;
  active = true;
  renderFileTabs();
  phaseDurations = {};
  runButton.disabled = compileButton.disabled = true;
  stopButton.disabled = false;

  const request: Request = {
    id,
    action,
    className: name,
    source: mainSource,
    javaVersion,
    language,
    scalaVersion: state.scalaVersion,
    ...(language === 'java' ? { compiler: state.javaCompiler, includeBytecode: true } : {}),
    ...(language === 'java' && extraFiles.length > 0
      ? {
          files: [
            { className: name, source: mainSource },
            ...extraFiles.map((file) => ({
              className: file.className.trim(),
              source: file.source,
            })),
          ],
        }
      : {}),
  };

  clock = setInterval(updateElapsed, 100);
  if (reuseWorker && worker) {
    setTimingPhase('compiling');
    setStatus('Compiling…', 'busy');
    timeout(COMPILE_TIMEOUT, 'Compilation');
    worker.postMessage({ request });
    return;
  }

  terminateWorker();
  setTimingPhase('loading');
  setStatus(`Loading ${languageNames[language]}…`, 'busy');
  loading.hidden = false;
  progress.value = 0;
  timeout(LOAD_TIMEOUT, 'Runtime loading');
  try {
    const [url, assets] = await Promise.all([
      loadWorker(),
      loadRuntime(
        javaVersion,
        ({ loaded, total }) => {
          if (!active || requestId !== id) return;
          progress.value = loaded / total;
          element('loading-text').textContent =
            `Loading ${languageNames[language]} · ${(loaded / 1024 / 1024).toFixed(1)} / ${(total / 1024 / 1024).toFixed(1)} MiB`;
        },
        target,
      ),
    ]);
    if (!active || requestId !== id) return;
    worker = new Worker(url, { type: 'module' });
    const currentWorker = worker;
    workerKey = key;
    // A warm worker can serve many requests after the one that created it.
    const workerFailed = (message?: string) => {
      if (worker !== currentWorker) return;
      if (!active) {
        terminateWorker();
        return;
      }
      append(`\n${message || 'The runtime stopped unexpectedly. Try again.'}\n`, 'stderr');
      finish('Runtime error · try again', 'error', false);
    };
    worker.addEventListener('error', (event) => workerFailed(event.message));
    worker.addEventListener('messageerror', () => workerFailed());
    sendWhenWorkerReady(
      currentWorker,
      { request, assets },
      handleWorkerMessage,
      () => active && requestId === id && worker === currentWorker,
      (error) => workerFailed(error instanceof Error ? error.message : String(error)),
    );
  } catch (error) {
    if (!active || requestId !== id) return;
    append(
      `${error instanceof Error ? error.message : 'WebAssembly and Web Workers are required.'}\n`,
      'stderr',
    );
    finish('Runtime unavailable', 'error', false);
  }
}

function updateVersion() {
  const version = Number(versionPicker.value);
  state.javaVersion = version as JavaVersion;
  const languageIcon = element<HTMLImageElement>('language-icon');
  languageIcon.src = languageIcons[language];
  versionPicker.disabled = compilerPicker.disabled = active || language !== 'java';
  element('java-picker').hidden = language !== 'java';
  element('compiler-picker').hidden = language !== 'java';
  element('scala-picker').hidden = language !== 'scala';
  tabBytecode.hidden = language !== 'java';
  if (language !== 'java' && activeOutputTab === 'bytecode') setOutputTab('console');
  element('source-pane').setAttribute('aria-label', `${languageNames[language]} source`);
  compileButton.textContent = language === 'java' ? 'Compile' : 'Check';
  element('main-help').textContent =
    language === 'java'
      ? version === JAVA_25
        ? 'Java 25 supports compact source files: write void main() without a class declaration and use IO.println(). Main class sets the file name. Use + above the editor to add additional Java files. Explicit classes and classic main methods also work; use a fully qualified Main class when declaring a package.'
        : 'Use a public static void main(String[] args) entry point. Set Main class to its fully qualified name when using a package, or add extra classes with + above the editor.'
      : 'Write a script with top-level statements, imports, and definitions. No main function is needed. External dependency directives and additional source files are unavailable.';
  updateClassControls();
  renderFileTabs();
  for (const option of examplePicker.options) {
    const example = examplesFor(target, state.javaVersion)[option.value];
    option.disabled = language === 'java' && example.minimumVersion > version;
    option.textContent =
      example.title + (option.disabled ? ` (Java ${example.minimumVersion}+)` : '');
  }
}

function populateExamples() {
  examplePicker.replaceChildren(
    ...Object.entries(examplesFor(target, state.javaVersion)).map(
      ([key, example]) => new Option(example.title, key),
    ),
  );
  const selected = state.drafts[target]?.example;
  examplePicker.value = selected && examples[target][selected] ? selected : 'hello';
}

function switchLanguage() {
  if (persistence.shouldRememberBeforeLanguageSwitch()) rememberDraft();
  terminateWorker();
  language = state.language = languagePicker.value as Language;
  state.scalaVersion = scalaPicker.value as ScalaVersion;
  target = executionTarget(language, state.scalaVersion);
  const draft = state.drafts[target];
  mainSource = draftSource();
  extraFiles = target === 'java' ? cloneFiles(draft?.files) : [];
  activeFileIndex = target === 'java' ? Math.min(draft?.activeFile ?? 0, extraFiles.length) : 0;
  syncingEditor = true;
  editor.dispatch({
    changes: {
      from: 0,
      to: editor.state.doc.length,
      insert: currentFileSource(),
    },
    effects: [
      languageCompartment.reconfigure(languageSupport(language)),
      attributesCompartment.reconfigure(
        EditorView.contentAttributes.of({
          'aria-label': `${languageNames[language]} source code`,
          spellcheck: 'false',
        }),
      ),
    ],
  });
  syncingEditor = false;
  className.value = draft?.className ?? 'Main';
  className.setCustomValidity('');
  extraClassName.setCustomValidity('');
  populateExamples();
  updateVersion();
  clearOutput();
  clearBytecode();
  elapsed.textContent = '';
  setStatus('Ready when you are');
  persistence.onLanguageSwitched();
  persist();
}

populateExamples();
updateVersion();
renderBytecodeView();

languagePicker.onchange = scalaPicker.onchange = switchLanguage;
element('language-icon').onclick = () => {
  if (languagePicker.disabled) return;
  languagePicker.focus();
  try {
    languagePicker.showPicker?.();
  } catch {
    /* showPicker is unsupported in some browsers. */
  }
};
versionPicker.onchange = () => {
  syncActiveFileFromEditor();
  terminateWorker();
  const nextSource = javaSourceForVersion(
    mainSource,
    examplePicker.value,
    Number(versionPicker.value) as JavaVersion,
  );
  mainSource = nextSource;
  if (activeFileIndex === 0) setEditorContent(mainSource);
  clearBytecode();
  updateVersion();
  save();
};
compilerPicker.onchange = () => {
  state.javaCompiler = compilerPicker.value as JavaCompiler;
  clearBytecode();
  save();
};
runButton.onclick = () => void start('run');
compileButton.onclick = () => void start(language === 'java' ? 'compile' : 'check');
stopButton.onclick = () => {
  append('\nStopped.\n', 'notice');
  finish('Stopped', 'ready', false);
};
clearButton.onclick = () => {
  if (activeOutputTab === 'bytecode') clearBytecode();
  else clearOutput();
};
className.oninput = () => {
  persistence.markEdited();
  className.setCustomValidity('');
  renderFileTabs();
  save();
};
extraClassName.oninput = () => {
  extraClassName.setCustomValidity('');
  if (activeFileIndex > 0 && extraFiles[activeFileIndex - 1]) {
    persistence.markEdited();
    extraFiles[activeFileIndex - 1].className = extraClassName.value;
    renderFileTabs();
    save();
  }
};
examplePicker.onchange = () => {
  const example = examplesFor(target, state.javaVersion)[examplePicker.value];
  mainSource = example.source;
  extraFiles = language === 'java' ? cloneFiles(example.files) : [];
  activeFileIndex = 0;
  setEditorContent(mainSource);
  className.value = 'Main';
  clearBytecode();
  updateClassControls();
  renderFileTabs();
  persistence.markEdited();
  save();
  editor.focus();
};
window.addEventListener('beforeunload', persist);
if (!navigator.userAgent.includes('Mac'))
  document.querySelector('.shortcut')!.textContent = 'Ctrl ↵';

if (embedOptions.autorun) {
  void start('run');
}
