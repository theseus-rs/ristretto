const playgroundHelp = `
  <section class="help-section">
    <h3>Write, check, run</h3>
    <p id="main-help">Java 25 supports compact source files with <code>void main()</code> and <code>IO.println()</code>. Earlier versions use <code>public static void main(String[] args)</code> inside a class.</p>
    <p>Compile checks Java source, and both Compile and Run populate the Bytecode tab with <code>javap</code> disassembly. Use <code>+</code> above the Java editor to compile multiple classes together. Check validates scripts without running their bodies; Clojure Check validates reader syntax only. Run starts a fresh program, reusing a warm Java compiler session across runs.</p>
    <div class="help-shortcut"><span>Run your code</span><kbd>⌘ / Ctrl + Enter</kbd></div>
  </section>
  <section class="help-section">
    <h3>Share &amp; embed</h3>
    <p>Use <b>Share</b> to copy a self-contained link (code is compressed into the URL fragment, never uploaded to a server) or an embeddable <code>&lt;iframe&gt;</code> snippet using <code>?embed=1</code>.</p>
  </section>
  <section class="help-section">
    <h3>On your device</h3>
    <p>The first run of each version downloads its Java runtime. Later runs reuse locally cached assets when browser storage is available. Each language and Scala generation keeps its own draft when you switch.</p>
  </section>
  <section class="help-section">
    <h3>Runtime &amp; limits</h3>
    <p>Java and the selected language’s standard libraries are included. Standard input is closed and arguments are empty. External dependencies, GUI, networking, and subprocesses are unavailable. Some Java APIs may be unsupported.</p>
    <p>Java compilation has a 10-minute limit; script checking and execution have a 15-minute limit. Java execution has a 30-second limit. Output is limited to 1 MiB. Compilation may take several minutes in Firefox. Stop interrupts either phase.</p>
  </section>`;

const jshellHelp = `
  <section class="help-section">
    <h3>A session that remembers</h3>
    <p>Variables, objects, imports, and methods stay until you reset, exit, switch Java versions, or reload. Previous snippets are not rerun with new input.</p>
    <p>Input history and your Java version are saved on this device when storage is available. Reloading starts a fresh session and keeps your history.</p>
  </section>
  <section class="help-section">
    <h3>At your fingertips</h3>
    <div class="help-shortcut"><span>Submit a line</span><kbd>Enter</kbd></div>
    <div class="help-shortcut"><span>Insert a line break</span><kbd>Shift + Enter</kbd></div>
    <div class="help-shortcut"><span>Recall input</span><kbd>↑ / ↓</kbd></div>
    <div class="help-shortcut"><span>Complete code or commands</span><kbd>Tab</kbd></div>
    <div class="help-shortcut"><span>Cancel incomplete input</span><kbd>Ctrl + C</kbd></div>
    <p>Paste multiline code, or keep typing when the prompt shows <code>...&gt;</code>.</p>
  </section>
  <section class="help-section">
    <h3>Useful commands</h3>
    <p class="help-commands"><code>/help</code> <code>/vars</code> <code>/methods</code> <code>/types</code> <code>/imports</code> <code>/list</code> <code>/drop</code> <code>/reset</code> <code>/exit</code></p>
    <p>Open script and <code>/open</code> use a file picker. <code>/save</code> downloads a script.</p>
  </section>
  <section class="help-section">
    <h3>Runtime &amp; limits</h3>
    <p>Ctrl+C cancels incomplete input without losing state. Interrupting running code, reaching the 10-minute submission limit, or exceeding 1 MiB of output ends the session.</p>
    <p>Standard input is closed. External dependencies, GUI, networking, and subprocesses are unavailable. Some Java APIs may be unsupported.</p>
  </section>`;

const desktopHelp = `
  <section class="help-section">
    <h3>AWT, Swing, Applets &amp; JNLP</h3>
    <p>Run unmodified OpenJDK AWT, Swing, Java2D, Applets (with <code>netscape.javascript.JSObject</code> LiveConnect), and Java Web Start (<code>.jnlp</code> + <code>javax.jnlp.*</code>) directly in your browser using Ristretto WebAssembly.</p>
    <p>Pick a built-in preset or drag and drop local <code>.jar</code>, <code>.jnlp</code>, <code>.html</code>, or <code>.java</code> files onto the desktop workspace.</p>
  </section>
  <section class="help-section">
    <h3>Privacy &amp; Sandbox</h3>
    <p>Strict local-only execution is enabled by default—your code and files stay on your device. Enable <b>Allow remote URL fetch</b> only when you explicitly want to load CORS-enabled remote <code>.jnlp</code> or <code>&lt;applet&gt;</code> codebases.</p>
  </section>
  <section class="help-section">
    <h3>Interactive controls</h3>
    <p>Drag window titlebars to move floating AWT/Swing windows, click to focus and interact, type directly into focused text fields, and use the collapsible Console drawer to inspect stdout/stderr output.</p>
  </section>`;

const doomHelp = `
  <section class="help-section">
    <h3>Shareware DOOM v1.9 in WebAssembly</h3>
    <p>Boots FreeDOS inside the pure-Java JPC x86 PC emulator and automatically launches Shareware DOOM v1.9 on Ristretto’s WebAssembly JVM with the Wasm JIT backend, Java2D VGA rendering, and Web Audio (Sound Blaster 16 SFX + AdLib OPL3 music).</p>
  </section>
  <section class="help-section">
    <h3>Controls</h3>
    <div class="help-shortcut"><span>Move / Turn</span><kbd>↑ ↓ ← →</kbd></div>
    <div class="help-shortcut"><span>Fire</span><kbd>Ctrl</kbd></div>
    <div class="help-shortcut"><span>Open doors / Activate switches</span><kbd>Space</kbd></div>
    <div class="help-shortcut"><span>Strafe</span><kbd>Alt + ← / →</kbd></div>
    <div class="help-shortcut"><span>Run</span><kbd>Shift</kbd></div>
    <div class="help-shortcut"><span>Weapons</span><kbd>1 – 7</kbd></div>
    <div class="help-shortcut"><span>Menu / Confirm</span><kbd>Esc / Enter</kbd></div>
  </section>
  <section class="help-section">
    <h3>Audio &amp; device storage</h3>
    <p>Everything runs locally on your device. The first visit downloads the Java 25 runtime and JPC bundle, which are cached in browser storage when available. Click the game viewport or press any key to unlock browser audio if autoplay starts muted.</p>
  </section>`;

export type Product = 'playground' | 'jshell' | 'desktop' | 'doom';

const HELP_CONFIG: Record<Product, { eyebrow: string; content: string }> = {
  playground: { eyebrow: 'Playground', content: playgroundHelp },
  jshell: { eyebrow: 'JShell', content: jshellHelp },
  desktop: { eyebrow: 'Desktop', content: desktopHelp },
  doom: { eyebrow: 'DOOM', content: doomHelp },
};

export function siteHelp(product: Product) {
  const { eyebrow, content } = HELP_CONFIG[product];
  return `<details class="header-help">
    <summary aria-label="Good to know" title="Good to know" aria-controls="site-help">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M9.5 9a2.5 2.5 0 1 1 4 2c-1 .7-1.5 1-1.5 2.5" stroke-linecap="round"/><circle cx="12" cy="17" r=".9" fill="currentColor" stroke="none"/></svg>
    </summary>
    <section id="site-help" class="help-card" aria-labelledby="help-title">
      <div class="help-heading"><div><span class="help-eyebrow">${eyebrow} guide</span><h2 id="help-title">Good to know</h2></div><button id="close-help" class="help-close" type="button" aria-label="Close guide"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" aria-hidden="true"><path d="m6 6 12 12M18 6 6 12"/></svg></button></div>
      <div class="help-content">${content}</div>
      <a class="help-notices" href="${import.meta.env.BASE_URL}notices.html" target="_blank" rel="noreferrer">Third-party notices <span aria-hidden="true">↗</span></a>
    </section>
  </details>`;
}
