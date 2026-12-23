// 60-byte WebAssembly module exporting a mutable i32 global (`p`) and pure-Wasm
// getter (`g`) / setter (`s`) functions.
//
// `wasm32-wasip3` links with `--cooperative-threading`, turning every function
// prologue/epilogue stack pointer access into `env.__wasm_get_stack_pointer` /
// `env.__wasm_set_stack_pointer`. jco implements those via JS `context.get` /
// `context.set`, which crosses the Wasm-to-JS boundary on every Rust function
// call and slows execution by ~100x. Backing slot 0 with a Wasm global keeps
// stack-pointer accesses pure Wasm-to-Wasm while syncing with `AsyncThread.storage`
// whenever jco saves or switches thread context (such as during `cabi_realloc`).
const STACK_POINTER_WASM = new Uint8Array([
  0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x09, 0x02, 0x60, 0x00, 0x01, 0x7f, 0x60,
  0x01, 0x7f, 0x00, 0x03, 0x03, 0x02, 0x00, 0x01, 0x06, 0x06, 0x01, 0x7f, 0x01, 0x41, 0x00, 0x0b,
  0x07, 0x0d, 0x03, 0x01, 0x67, 0x00, 0x00, 0x01, 0x73, 0x00, 0x01, 0x01, 0x70, 0x03, 0x00, 0x0a,
  0x0d, 0x02, 0x04, 0x00, 0x23, 0x00, 0x0b, 0x06, 0x00, 0x20, 0x00, 0x24, 0x00, 0x0b,
]);

function replaceOnce(source, target, replacement, label) {
  const index = source.indexOf(target);
  if (index === -1) {
    throw new Error(`optimizeRunner: failed to locate ${label} in transpiled runner.js`);
  }
  if (source.indexOf(target, index + target.length) !== -1) {
    throw new Error(`optimizeRunner: multiple matches for ${label} in transpiled runner.js`);
  }
  return source.slice(0, index) + replacement + source.slice(index + target.length);
}

export function optimizeRunner(files) {
  const runnerKey = 'runner.js';
  const raw = files[runnerKey];
  if (!raw) throw new Error('optimizeRunner: missing runner.js');
  let js = typeof raw === 'string' ? raw : new TextDecoder().decode(raw);

  // jco already wakes these waiters when stream data arrives. Deferring that notification
  // to a timer lets Java close and reopen a file before its accepted bytes reach the host.
  js = replaceOnce(
    js,
    `do {\n\t\t\t\tthis.hasPendingEvent() || await new Promise((resolve) => this.#pendingEventWaiters.push(resolve));\n\t\t\t\tawait new Promise((resolve) => setTimeout(resolve));\n\t\t\t} while (!this.hasPendingEvent());`,
    `while (!this.hasPendingEvent()) await new Promise((resolve) => this.#pendingEventWaiters.push(resolve));`,
    'stream event notification',
  );

  js = replaceOnce(
    js,
    `function __jcoEmbeddedRuntime$initializeAsyncThreadClass(context) {\n\tlet { lookup: _lookup, registers: _registers } = context;`,
    `function __jcoEmbeddedRuntime$initializeAsyncThreadClass(context) {\n\tlet { lookup: _lookup, registers: _registers, spGlobal: _spGlobal } = context;`,
    'AsyncThread initializer header',
  );

  js = replaceOnce(
    js,
    `\t\t#startFn = null;\n\t\tstorage = [0, 0];`,
    `\t\t#startFn = null;\n\t\t#storage = [0, 0];\n\t\tget storage() {\n\t\t\tlet g = _spGlobal?.();\n\t\t\tif (g) this.#storage[0] = g.value;\n\t\t\treturn this.#storage;\n\t\t}\n\t\tset storage(v) {\n\t\t\tthis.#storage = v;\n\t\t\tlet g = _spGlobal?.();\n\t\t\tif (g) g.value = v[0];\n\t\t}`,
    'AsyncThread storage field',
  );

  js = replaceOnce(
    js,
    `\tlet _jcoTaskCreateContext = {\n\t\tAsyncTask,\n\t\tAsyncThread: _jcoInitializeAsyncThreadClass({\n\t\t\tlookup: _jcoComponentStateLookupContext,\n\t\t\tregisters: CURRENT_TASK_META,\n\t\t\ttraps: _jcoComponentRecordTrapContext\n\t\t}),`,
    `\tlet _spGlobalRef = null;\n\tlet _jcoTaskCreateContext = {\n\t\tAsyncTask,\n\t\tAsyncThread: _jcoInitializeAsyncThreadClass({\n\t\t\tlookup: _jcoComponentStateLookupContext,\n\t\t\tregisters: CURRENT_TASK_META,\n\t\t\ttraps: _jcoComponentRecordTrapContext,\n\t\t\tspGlobal: () => _spGlobalRef\n\t\t}),`,
    '_jcoTaskCreateContext AsyncThread initialization',
  );

  js = replaceOnce(
    js,
    `\t\t\t({exports: exports0} = yield instantiateCore(yield module1));`,
    `\t\t\tconst { exports: _spExports } = yield instantiateCore(yield getCoreModule("runner.stack-pointer.wasm"));\n\t\t\t_spGlobalRef = _spExports.p;\n\t\t\t({exports: exports0} = yield instantiateCore(yield module1));`,
    'stack-pointer helper instantiation',
  );

  js = replaceOnce(
    js,
    `\t\t\t\tenv: {\n\t\t\t\t\t__wasm_get_stack_pointer: contextGet.bind(null, _jcoThreadLookupContext, {\n\t\t\t\t\t\tcomponentIdx: 0,\n\t\t\t\t\t\tslot: 0\n\t\t\t\t\t}),\n\t\t\t\t\t__wasm_get_tls_base: Object.assign(exports0["$get-tls-base"], { _jcoMaySuspend: !1 }),\n\t\t\t\t\t__wasm_set_stack_pointer: contextSet.bind(null, _jcoThreadLookupContext, {\n\t\t\t\t\t\tcomponentIdx: 0,\n\t\t\t\t\t\tslot: 0\n\t\t\t\t\t}),\n\t\t\t\t\t__wasm_set_tls_base: Object.assign(exports0["$set-tls-base"], { _jcoMaySuspend: !1 })\n\t\t\t\t},`,
    `\t\t\t\tenv: {\n\t\t\t\t\t__wasm_get_stack_pointer: _spExports.g,\n\t\t\t\t\t__wasm_get_tls_base: Object.assign(exports0["$get-tls-base"], { _jcoMaySuspend: !1 }),\n\t\t\t\t\t__wasm_set_stack_pointer: _spExports.s,\n\t\t\t\t\t__wasm_set_tls_base: Object.assign(exports0["$set-tls-base"], { _jcoMaySuspend: !1 })\n\t\t\t\t},`,
    'env stack-pointer imports',
  );

  // Bypass jco's heavyweight AsyncTask/Subtask/Map machinery on pure synchronous WASI clock reads
  // (`monotonic-clock#now` and `system-clock#now`), which are invoked tens of thousands of times
  // per second by `Instant::now()`, `System.nanoTime()`, and `System.currentTimeMillis()`.
  const monoMatch =
    /_trampoline(\d+)\.fnName = "wasi:clocks\/monotonic-clock@0\.3\.\d+#(now(?:\$\d+)?)";/.exec(js);
  if (monoMatch) {
    const idx = monoMatch[1];
    const monoFn = monoMatch[2];
    const monoBindRe = new RegExp(
      `let trampoline${idx} = _lowerImportBackwardsCompat\\.bind\\([\\s\\S]*?importFn: _trampoline${idx}\\n\\t\\t\\}\\);`,
    );
    const monoBind = monoBindRe.exec(js);
    if (!monoBind) {
      throw new Error('optimizeRunner: failed to locate monotonic-clock#now binding');
    }
    js = replaceOnce(
      js,
      monoBind[0],
      `let trampoline${idx} = () => ${monoFn}();`,
      'monotonic-clock#now binding',
    );
    js = replaceOnce(
      js,
      `_guardTrap(_jcoComponentRecordTrapContext, 0, trampoline${idx}, !1)`,
      `trampoline${idx}`,
      'monotonic-clock#now guard',
    );
  } else {
    console.warn(
      'optimizeRunner: monotonic-clock#now trampoline not found; skipping fast clock patch',
    );
  }

  const sysMatch =
    /_trampoline(\d+)\.fnName = "wasi:clocks\/system-clock@0\.3\.\d+#(now(?:\$\d+)?)";/.exec(js);
  if (sysMatch) {
    const idx = sysMatch[1];
    const sysFn = sysMatch[2];
    const sysBindRe = new RegExp(
      `let trampoline${idx} = _lowerImportBackwardsCompat\\.bind\\([\\s\\S]*?importFn: _trampoline${idx}\\n\\t\\t\\}\\);`,
    );
    const sysBind = sysBindRe.exec(js);
    if (!sysBind) {
      throw new Error('optimizeRunner: failed to locate system-clock#now binding');
    }
    js = replaceOnce(
      js,
      sysBind[0],
      `let trampoline${idx} = (arg0) => {\n\t\t\tconst { seconds, nanoseconds } = ${sysFn}();\n\t\t\tconst dv = dataView(_jcoDataViewCacheContext, memory0);\n\t\t\tconst p = arg0 >>> 0;\n\t\t\tdv.setBigInt64(p, seconds, !0);\n\t\t\tdv.setUint32(p + 8, nanoseconds >>> 0, !0);\n\t\t};`,
      'system-clock#now binding',
    );
    js = replaceOnce(
      js,
      `_guardTrap(_jcoComponentRecordTrapContext, 0, trampoline${idx}, !1)`,
      `trampoline${idx}`,
      'system-clock#now guard',
    );
  } else {
    console.warn(
      'optimizeRunner: system-clock#now trampoline not found; skipping fast clock patch',
    );
  }

  files[runnerKey] = new TextEncoder().encode(js);
  files['runner.stack-pointer.wasm'] = STACK_POINTER_WASM;
}
