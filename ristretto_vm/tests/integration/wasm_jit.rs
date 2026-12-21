//! End-to-end Rust `wasmtime` embedder harness executing `ristretto_vm` (`wasm32-wasip3`) with
//! the live Cranelift-to-WebAssembly JIT backend over shared linear memory, growable
//! `__indirect_function_table`, and shared `env.__ristretto_exc_tag`.
//!
//! Runs:
//! 1. `fast_jit` integration suite (TLAB, shadow frames, exceptions, stack traces, `StackWalker`,
//!    polymorphic calls, invokedynamic, synchronized monitors/wait-notify/contention, `-Xbatch`).
//! 2. `tier2_jit` integration suite (CHA virtual/interface devirtualization + dynamic invalidation,
//!    bimorphic speculative inlining + guard-miss fallback, Escape Analysis lock elision + scalar
//!    replacement with GC, hot-loop OSR, mid-loop CHA deopt, tail-call elimination).
//! 3. Differential conformance suites (`tests/conformance/jvms/jit_runtime/*`,
//!    `tests/conformance/jvms/ch5_linking/s5_4_4_protected`,
//!    `tests/conformance/jvms/ch6_instructions/s6_5_arith_edge_jit_parity`) verified against the
//!    reference JDK `java` oracle.
//! 4. WASI Preview 3 JPC x86 Shareware DOOM v1.9 benchmarks (`wasi_jpc_doom_sustains_50mhz` and
//!    `wasi_jpc_doom_gui_sustains_35fps`) executed via `jco` + Node.js >= 24 (V8) at full
//!    optimization (avoiding Wasmtime 51's `config.guest_debug(true)` instrumentation overhead).
#![expect(
    clippy::expect_used,
    clippy::panic_in_result_fn,
    reason = "integration test harness embeds Wasmtime and drives full guest VM runs"
)]

use super::common;

use ristretto_classloader::JAVA_25_VERSION;
use ristretto_vm::Error::InternalError;
use ristretto_vm::Result;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use wasmtime::component::{Component, Linker, ResourceTable};
use wasmtime::{
    Config, Engine, Extern, FuncType, Instance, Memory, Module, OptLevel, Ref, Store,
    StoreContextMut, Table, Tag, TagType, ValType,
};
// Wasmtime shares this output buffer between its Preview 2 and Preview 3 implementations.
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;
use wasmtime_wasi::p3::{self, bindings::Command as WasiCommand};
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wasmtime_wasi_http::{
    RequestOptions, WasiBody, WasiHttpCtx, WasiHttpCtxView, WasiHttpHooks, WasiHttpView,
};

const TABLE_GROWTH_BATCH: u64 = 256;

#[derive(Clone, Copy)]
struct GuestExports {
    memory: Memory,
    table: Table,
    exc_tag: Tag,
}

struct HostState {
    wasi: WasiCtx,
    http: WasiHttpCtx,
    offline: Offline,
    resources: ResourceTable,
    guest: Option<GuestExports>,
    free_slots: Vec<u32>,
    compiled_count: u64,
    released_count: u64,
    compile_ns: u64,
}

// The class loader imports wasi:http for JDK downloads. Tests preopen all
// inputs and must never fetch a JDK from the network.
struct Offline;

type HttpFuture<T> = Box<dyn Future<Output = wasmtime_wasi_http::Result<T>> + Send>;

impl WasiHttpHooks for Offline {
    fn send_request(
        &mut self,
        _request: http::Request<WasiBody>,
        _options: Option<RequestOptions>,
        _completion: HttpFuture<()>,
    ) -> HttpFuture<(http::Response<WasiBody>, HttpFuture<()>)> {
        Box::new(async { Err(wasmtime_wasi_http::Error::HttpRequestDenied) })
    }
}

impl WasiHttpView for HostState {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http,
            table: &mut self.resources,
            hooks: &mut self.offline,
        }
    }
}

impl WasiView for HostState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.resources,
        }
    }
}

struct CompiledGuest {
    engine: Engine,
    component: Component,
}

struct GuestRunOutput {
    exit_code: i32,
    stdout: String,
    stderr: String,
    host_compiled: u64,
    host_released: u64,
    host_compile_ms: f64,
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn ensure_guest_wasm_path() -> Result<PathBuf> {
    static GUEST_WASM: OnceLock<PathBuf> = OnceLock::new();
    static BUILD_LOCK: Mutex<()> = Mutex::new(());
    if let Some(path) = GUEST_WASM.get() {
        return Ok(path.clone());
    }
    let _build_guard = BUILD_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(path) = GUEST_WASM.get() {
        return Ok(path.clone());
    }
    if let Ok(explicit) = std::env::var("RISTRETTO_WASM_JIT_GUEST") {
        let path = PathBuf::from(explicit);
        if path.exists() {
            let _ = GUEST_WASM.set(path.clone());
            return Ok(path);
        }
    }
    let root = workspace_root();
    let target_dir = if std::env::var_os("CARGO_LLVM_COV").is_some() {
        root.join("target")
    } else {
        std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from)
    };
    let mut cmd = Command::new("cargo");
    for (key, _) in std::env::vars_os() {
        let key_str = key.to_string_lossy();
        if key_str.starts_with("CARGO_LLVM_COV")
            || key_str.starts_with("__CARGO_LLVM_COV")
            || matches!(
                key_str.as_ref(),
                "RUSTC_WRAPPER"
                    | "RUSTC_WORKSPACE_WRAPPER"
                    | "CARGO_ENCODED_RUSTFLAGS"
                    | "CARGO_TARGET_WASM32_WASIP3_RUSTFLAGS"
                    | "LLVM_PROFILE_FILE"
                    | "CARGO_INCREMENTAL"
            )
        {
            cmd.env_remove(&key);
        }
    }
    cmd.current_dir(&root)
        .env("CARGO_TARGET_DIR", &target_dir)
        .env(
            "RUSTFLAGS",
            "-C link-arg=-zstack-size=8388608 -C link-arg=--export-table -C link-arg=--growable-table -C target-feature=+simd128,+bulk-memory",
        )
        .args([
            "build",
            "--release",
            "--target",
            "wasm32-wasip3",
            "-p",
            "ristretto_vm",
            "--no-default-features",
            "--features",
            "gui",
            "--example",
            "wasm_jit_guest",
        ]);
    let status = cmd
        .status()
        .map_err(|e| InternalError(format!("failed to build wasm_jit_guest: {e}")))?;
    if !status.success() {
        return Err(InternalError(format!(
            "cargo build wasm_jit_guest failed with status {status}"
        )));
    }
    let wasm_path = target_dir.join("wasm32-wasip3/release/examples/wasm_jit_guest.wasm");
    if !wasm_path.exists() {
        return Err(InternalError(format!(
            "built wasm_jit_guest missing at {}",
            wasm_path.display()
        )));
    }
    let _ = GUEST_WASM.set(wasm_path.clone());
    Ok(wasm_path)
}

fn compiled_guest() -> Result<&'static CompiledGuest> {
    static COMPILED: OnceLock<CompiledGuest> = OnceLock::new();
    static COMPILE_LOCK: Mutex<()> = Mutex::new(());
    if let Some(compiled) = COMPILED.get() {
        return Ok(compiled);
    }
    let _compile_guard = COMPILE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(compiled) = COMPILED.get() {
        return Ok(compiled);
    }
    let wasm_path = ensure_guest_wasm_path()?;
    let mut config = Config::new();
    config.wasm_component_model_async(true);
    // Wasmtime exposes the component's core instances through the guest debugging API.
    config.guest_debug(true);
    config.max_wasm_stack(8 * 1024 * 1024);
    config.async_stack_size(16 * 1024 * 1024);
    config.wasm_simd(true);
    config.wasm_tail_call(true);
    config.wasm_exceptions(true);
    config.memory_may_move(false);
    config.cranelift_opt_level(OptLevel::Speed);
    let engine =
        Engine::new(&config).map_err(|e| InternalError(format!("wasmtime engine error: {e}")))?;
    let component = Component::from_file(&engine, &wasm_path)
        .map_err(|e| InternalError(format!("wasmtime compile guest error: {e}")))?;
    let _ = COMPILED.set(CompiledGuest { engine, component });
    Ok(COMPILED.get().expect("compiled guest initialized"))
}

/// Link each generated core module to the same heap, table, and exception tag as the VM.
async fn compile_module(
    mut store: StoreContextMut<'_, HostState>,
    bytes: &[u8],
) -> wasmtime::Result<u32> {
    let started = Instant::now();
    let guest = store
        .data()
        .guest
        .ok_or_else(|| wasmtime::format_err!("missing VM exports"))?;
    let module = Module::new(store.engine(), bytes)?;
    let mut imports = Vec::with_capacity(3);
    for import in module.imports() {
        imports.push(match (import.module(), import.name()) {
            ("env", "memory") => Extern::Memory(guest.memory),
            ("env", "__indirect_function_table") => Extern::Table(guest.table),
            ("env", "__ristretto_exc_tag") => Extern::Tag(guest.exc_tag),
            (m, n) => wasmtime::bail!("unexpected JIT module import {m}.{n}"),
        });
    }
    let instance = Instance::new_async(&mut store, &module, &imports).await?;
    let func = instance
        .get_func(&mut store, "f")
        .ok_or_else(|| wasmtime::format_err!("JIT module missing export `f`"))?;
    let slot = if let Some(reused) = store.data_mut().free_slots.pop() {
        reused
    } else {
        let base = guest
            .table
            .grow(&mut store, TABLE_GROWTH_BATCH, Ref::Func(None))?;
        let free = &mut store.data_mut().free_slots;
        for extra in (base + 1)..(base + TABLE_GROWTH_BATCH) {
            free.push(u32::try_from(extra)?);
        }
        u32::try_from(base)?
    };
    if let Err(error) = guest
        .table
        .set(&mut store, u64::from(slot), Ref::Func(Some(func)))
    {
        store.data_mut().free_slots.push(slot);
        return Err(error);
    }
    let data = store.data_mut();
    data.compiled_count += 1;
    data.compile_ns = data
        .compile_ns
        .saturating_add(u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX));
    Ok(slot)
}

async fn execute_component(
    guest: &CompiledGuest,
    store: &mut Store<HostState>,
) -> wasmtime::Result<i32> {
    let mut linker = Linker::<HostState>::new(&guest.engine);
    p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
    let mut compiler = linker.instance("ristretto:jit/compiler")?;
    compiler.func_wrap_async("compile", |store, (bytes,): (Vec<u8>,)| {
        Box::new(async move {
            let result = compile_module(store, &bytes)
                .await
                .map_err(|error| format!("{error:#}"));
            Ok((result,))
        })
    })?;
    compiler.func_wrap("release", |mut store, (slot,): (u32,)| {
        let guest = store
            .data()
            .guest
            .ok_or_else(|| wasmtime::format_err!("missing VM exports"))?;
        guest
            .table
            .set(&mut store, u64::from(slot), Ref::Func(None))?;
        let state = store.data_mut();
        state.free_slots.push(slot);
        state.released_count += 1;
        Ok(())
    })?;

    let command = WasiCommand::instantiate_async(&mut *store, &guest.component, &linker).await?;
    // The canonical ABI passes the module bytes, but generated functions must still
    // be installed in the Rust guest's own indirect function table.
    let (memory, table) = store
        .debug_all_instances()
        .into_iter()
        .find_map(|instance| {
            Some((
                instance.get_memory(&mut *store, "memory")?,
                instance.get_table(&mut *store, "__indirect_function_table")?,
            ))
        })
        .ok_or_else(|| {
            wasmtime::format_err!("missing guest memory or __indirect_function_table")
        })?;
    let tag_ty = TagType::new(FuncType::new(&guest.engine, [ValType::I64], []));
    let exc_tag = Tag::new(&mut *store, &tag_ty)?;
    store.data_mut().guest = Some(GuestExports {
        memory,
        table,
        exc_tag,
    });

    let result = store
        .run_concurrent(async move |accessor| command.wasi_cli_run().call_run(accessor).await)
        .await?;
    match result {
        Ok(Ok(())) => Ok(0),
        Ok(Err(())) => Ok(1),
        Err(error) => match error.downcast_ref::<wasmtime_wasi::I32Exit>() {
            Some(exit) => Ok(exit.0),
            None => Err(error),
        },
    }
}

fn run_guest(
    jdk_home: &Path,
    preopens: &[(&Path, &str)],
    guest_args: &[String],
) -> Result<GuestRunOutput> {
    let guest = compiled_guest()?;
    let stdout_pipe = MemoryOutputPipe::new(4 * 1024 * 1024);
    let stderr_pipe = MemoryOutputPipe::new(4 * 1024 * 1024);

    let mut wasi_builder = WasiCtxBuilder::new();
    let mut argv = Vec::with_capacity(guest_args.len() + 1);
    argv.push("wasm_jit_guest".to_owned());
    argv.extend(guest_args.iter().cloned());
    wasi_builder
        .args(&argv)
        .env("DISPLAY", ":0")
        .stdout(stdout_pipe.clone())
        .stderr(stderr_pipe.clone());
    if let Ok(val) = std::env::var("RISTRETTO_FAST_JIT_TRACE") {
        wasi_builder.env("RISTRETTO_FAST_JIT_TRACE", &val);
    }
    wasi_builder
        .preopened_dir(jdk_home, "/jdk", FsPerms::ReadOnly)
        .map_err(|e| InternalError(format!("preopen /jdk failed: {e}")))?;
    for (host_path, guest_path) in preopens {
        wasi_builder
            .preopened_dir(host_path, guest_path, FsPerms::ReadOnly)
            .map_err(|e| InternalError(format!("preopen {guest_path} failed: {e}")))?;
    }

    let mut store = Store::new(
        &guest.engine,
        HostState {
            wasi: wasi_builder.build(),
            http: WasiHttpCtx::default(),
            offline: Offline,
            resources: ResourceTable::new(),
            guest: None,
            free_slots: Vec::new(),
            compiled_count: 0,
            released_count: 0,
            compile_ns: 0,
        },
    );
    let exit_code = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(execute_component(guest, &mut store))
        .map_err(|error| {
            let stdout = String::from_utf8_lossy(&stdout_pipe.contents()).into_owned();
            let stderr = String::from_utf8_lossy(&stderr_pipe.contents()).into_owned();
            InternalError(format!(
                "wasmtime error: {error:#}\nstdout:\n{stdout}\nstderr:\n{stderr}"
            ))
        })?;
    let data = store.data();
    let host_compiled = data.compiled_count;
    let host_released = data.released_count;
    let host_compile_ms = Duration::from_nanos(data.compile_ns).as_secs_f64() * 1_000.0;
    drop(store);

    Ok(GuestRunOutput {
        exit_code,
        stdout: String::from_utf8_lossy(&stdout_pipe.contents()).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_pipe.contents()).into_owned(),
        host_compiled,
        host_released,
        host_compile_ms,
    })
}

fn collect_java_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_java_files(&path, out)?;
        } else if path.extension().and_then(|s| s.to_str()) == Some("java") {
            out.push(path);
        }
    }
    Ok(())
}

fn compile_dir_all_java(
    jdk_home: &Path,
    source_dir: &Path,
    output_dir: &Path,
    extra_cp: &[PathBuf],
) -> Result<()> {
    let mut sources = Vec::new();
    collect_java_files(source_dir, &mut sources)?;
    sources.sort();
    let out = common::java::compile_sources(
        jdk_home,
        source_dir,
        output_dir,
        &sources,
        extra_cp,
        None,
        false,
        Duration::from_secs(60),
    )?;
    if !out.success() {
        return Err(InternalError(format!(
            "javac failed for {}:\nstdout: {}\nstderr: {}",
            source_dir.display(),
            out.stdout,
            out.stderr
        )));
    }
    Ok(())
}

fn compile_conformance_support(jdk_home: &Path) -> Result<PathBuf> {
    static SUPPORT_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
    let mut guard = SUPPORT_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(dir) = guard.as_ref() {
        return Ok(dir.clone());
    }
    let root = workspace_root();
    let source = root.join("tests/conformance/support");
    let output = root.join("target/wasm-jit-conformance-support");
    compile_dir_all_java(jdk_home, &source, &output, &[])?;
    *guard = Some(output.clone());
    Ok(output)
}

fn run_reference_java(jdk_home: &Path, class_paths: &[&Path], main_class: &str) -> Result<String> {
    let mut cmd = common::java::command(jdk_home, "java");
    let cp = std::env::join_paths(class_paths)
        .map_err(|e| InternalError(format!("join_paths failed: {e}")))?;
    cmd.arg("-cp").arg(cp).arg(main_class);
    let output = cmd
        .output()
        .map_err(|e| InternalError(format!("reference java failed: {e}")))?;
    if !output.status.success() {
        return Err(InternalError(format!(
            "reference java exited with {}:\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"))
}

#[test]
fn wasmtime_fast_jit_suite() -> Result<()> {
    let jdk_home = common::java::home(JAVA_25_VERSION)?;
    let root = workspace_root();
    let fixture_out = root.join("target/wasm-jit-fast-fixture");
    compile_dir_all_java(
        &jdk_home,
        &root.join("ristretto_vm/tests/fixtures/fast_jit"),
        &fixture_out,
        &[],
    )?;

    let out = run_guest(
        &jdk_home,
        &[(&fixture_out, "/cp")],
        &[
            "--java-home".to_owned(),
            "/jdk".to_owned(),
            "--cp".to_owned(),
            "/cp".to_owned(),
            "--suite".to_owned(),
            "fast_jit".to_owned(),
        ],
    )?;
    eprintln!(
        "[wasmtime_fast_jit_suite] host_compiled={} host_released={} host_compile_ms={:.1}\n{}",
        out.host_compiled, out.host_released, out.host_compile_ms, out.stderr
    );
    assert_eq!(
        out.exit_code, 0,
        "fast_jit suite failed:\nstdout:\n{}\nstderr:\n{}",
        out.stdout, out.stderr
    );
    assert!(
        out.stdout.contains("PASS fast_jit"),
        "missing PASS marker:\n{}",
        out.stdout
    );
    assert!(
        out.host_compiled > 0,
        "expected Wasm JIT to compile modules"
    );
    Ok(())
}

#[test]
fn wasmtime_tier2_jit_suite() -> Result<()> {
    let jdk_home = common::java::home(JAVA_25_VERSION)?;
    let root = workspace_root();
    let fixture_out = root.join("target/wasm-jit-tier2-fixture");
    compile_dir_all_java(
        &jdk_home,
        &root.join("ristretto_vm/tests/fixtures/tier2_jit"),
        &fixture_out,
        &[],
    )?;

    let out = run_guest(
        &jdk_home,
        &[(&fixture_out, "/cp")],
        &[
            "--java-home".to_owned(),
            "/jdk".to_owned(),
            "--cp".to_owned(),
            "/cp".to_owned(),
            "--suite".to_owned(),
            "tier2_jit".to_owned(),
        ],
    )?;
    eprintln!(
        "[wasmtime_tier2_jit_suite] host_compiled={} host_released={} host_compile_ms={:.1}\n{}",
        out.host_compiled, out.host_released, out.host_compile_ms, out.stderr
    );
    assert_eq!(
        out.exit_code, 0,
        "tier2_jit suite failed:\nstdout:\n{}\nstderr:\n{}",
        out.stdout, out.stderr
    );
    assert!(
        out.stdout.contains("PASS tier2_jit"),
        "missing PASS marker:\n{}",
        out.stdout
    );
    assert!(
        out.host_compiled > 0,
        "expected Wasm JIT to compile modules"
    );
    Ok(())
}

/// Returns the JDK home mounted at `/jdk` inside the `wasm32-wasip1` guest.
///
/// The WASI guest runs with Unix-flavored intrinsics, so on Windows hosts we prefer a cached
/// Unix JDK (`linux-x64` / `macos-aarch64`) alongside the Windows host JDK used for `javac` and
/// reference `java`.
fn guest_jdk_home(host_jdk: &Path) -> PathBuf {
    if let Ok(explicit) = std::env::var("RISTRETTO_WASM_JDK_HOME") {
        let p = PathBuf::from(explicit);
        if p.exists() {
            return p;
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(ristretto_root) = host_jdk.parent().and_then(Path::parent) {
            for platform in ["linux-x64", "macos-aarch64"] {
                let candidate_root = ristretto_root.join(platform);
                let direct = candidate_root.join(JAVA_25_VERSION);
                if direct.is_dir() {
                    return direct;
                }
                if let Ok(entries) = std::fs::read_dir(&candidate_root) {
                    let mut matches: Vec<PathBuf> = entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.is_dir()
                                && p.file_name()
                                    .and_then(|n| n.to_str())
                                    .is_some_and(|n| n == "25" || n.starts_with("25."))
                        })
                        .collect();
                    matches.sort();
                    if let Some(found) = matches.pop() {
                        return found;
                    }
                }
            }
        }
    }
    host_jdk.to_path_buf()
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "differential conformance harness across Wasm JIT, Wasm interpreter, and OpenJDK"
)]
fn wasmtime_conformance_jit_and_protected_suite() -> Result<()> {
    let jdk_home = common::java::home(JAVA_25_VERSION)?;
    let guest_jdk = guest_jdk_home(&jdk_home);
    let root = workspace_root();
    let support_out = compile_conformance_support(&jdk_home)?;

    // Dynamically include every non-contended fixture under `tests/conformance/jvms/jit_runtime/`
    // (single-threaded WASI skips `monitor_async_contention` which requires concurrent OS
    // threads) plus the linked JVMS protection and arithmetic parity cases.
    let mut cases: Vec<(String, String)> = Vec::new();
    let jit_runtime_dir = root.join("tests/conformance/jvms/jit_runtime");
    let mut jit_dirs: Vec<String> = std::fs::read_dir(&jit_runtime_dir)
        .map_err(|e| InternalError(format!("read_dir jit_runtime failed: {e}")))?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            if !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let name = entry.file_name().to_str()?.to_owned();
            if name.starts_with('_') || name == "monitor_async_contention" {
                return None;
            }
            Some(name)
        })
        .collect();
    jit_dirs.sort();
    assert!(
        jit_dirs.len() >= 15,
        "expected expanded jvms/jit_runtime fixtures (>= 15), found {}",
        jit_dirs.len()
    );
    for dir_name in jit_dirs {
        cases.push((
            format!("jit_{dir_name}"),
            format!("tests/conformance/jvms/jit_runtime/{dir_name}"),
        ));
    }
    cases.push((
        "jvms_5_4_4_protected".to_owned(),
        "tests/conformance/jvms/ch5_linking/s5_4_4_protected".to_owned(),
    ));
    cases.push((
        "jvms_6_5_arith_parity".to_owned(),
        "tests/conformance/jvms/ch6_instructions/s6_5_arith_edge_jit_parity".to_owned(),
    ));

    for (name, rel_dir) in &cases {
        let src_dir = root.join(rel_dir);
        let out_dir = root.join(format!("target/wasm-jit-conformance/{name}"));
        compile_dir_all_java(
            &jdk_home,
            &src_dir,
            &out_dir,
            std::slice::from_ref(&support_out),
        )?;

        let expected = run_reference_java(&jdk_home, &[&out_dir, &support_out], "Test")?;
        let base_args = vec![
            "--java-home".to_owned(),
            "/jdk".to_owned(),
            "--cp".to_owned(),
            "/cp".to_owned(),
            "--cp".to_owned(),
            "/support".to_owned(),
            "--main".to_owned(),
            "Test".to_owned(),
        ];
        let wasm_out = run_guest(
            &guest_jdk,
            &[(&out_dir, "/cp"), (&support_out, "/support")],
            &base_args,
        )?;
        let mut interp_args = base_args;
        interp_args.push("--interpreted".to_owned());
        let wasm_int_out = run_guest(
            &guest_jdk,
            &[(&out_dir, "/cp"), (&support_out, "/support")],
            &interp_args,
        )?;
        eprintln!(
            "[conformance:{name}] jit_exit={} int_exit={} compiled={} host_compile_ms={:.1}",
            wasm_out.exit_code,
            wasm_int_out.exit_code,
            wasm_out.host_compiled,
            wasm_out.host_compile_ms
        );
        assert_eq!(
            wasm_int_out.exit_code, 0,
            "conformance {name} (wasm interpreter) failed:\nstdout:\n{}\nstderr:\n{}",
            wasm_int_out.stdout, wasm_int_out.stderr
        );
        assert_eq!(
            wasm_out.exit_code, 0,
            "conformance {name} (wasm JIT) failed:\nstdout:\n{}\nstderr:\n{}",
            wasm_out.stdout, wasm_out.stderr
        );
        assert_eq!(
            wasm_out.stdout.replace("\r\n", "\n"),
            expected.replace("\r\n", "\n"),
            "conformance {name} Wasm JIT output mismatch vs reference OpenJDK"
        );
        assert_eq!(
            wasm_out.stdout.replace("\r\n", "\n"),
            wasm_int_out.stdout.replace("\r\n", "\n"),
            "conformance {name} Wasm JIT output mismatch vs Wasm interpreter"
        );
        assert!(
            wasm_out.host_compiled > 0,
            "conformance {name} did not invoke Wasm JIT"
        );
        assert_eq!(
            wasm_int_out.host_compiled, 0,
            "conformance {name} interpreter unexpectedly invoked Wasm JIT"
        );
    }
    Ok(())
}

fn find_cached_jpc_doom_jar() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("RISTRETTO_JPC_DOOM_JAR") {
        let p = PathBuf::from(explicit);
        if p.exists() {
            return Some(p);
        }
    }
    let web_runtime = workspace_root().join("web/public/runtime");
    if let Ok(entries) = std::fs::read_dir(&web_runtime) {
        let mut best_web: Option<(std::time::SystemTime, PathBuf)> = None;
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if name.ends_with("-jpc.jar") {
                let mtime = entry
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .unwrap_or(std::time::UNIX_EPOCH);
                if best_web
                    .as_ref()
                    .is_none_or(|(t, p)| mtime > *t || (mtime == *t && path > *p))
                {
                    best_web = Some((mtime, path));
                }
            }
        }
        if let Some((_, path)) = best_web {
            return Some(path);
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let jpc_dir = home.join(".ristretto/jpc");
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(jpc_dir).ok()?.flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name.starts_with("jpc-")
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
        {
            let mtime = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(std::time::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
                best = Some((mtime, path));
            }
        }
    }
    best.map(|(_, p)| p)
}

fn find_jspi_node_runner() -> Option<(PathBuf, PathBuf)> {
    static NODE_RUNNER: OnceLock<Option<(PathBuf, PathBuf)>> = OnceLock::new();
    NODE_RUNNER
        .get_or_init(|| {
            let root = workspace_root();
            let script = root.join("web/scripts/run-wasi-jit-guest.mjs");
            let jco_pkg = root.join("web/node_modules/@bytecodealliance/jco-transpile");
            if !script.exists() || !jco_pkg.exists() {
                return None;
            }
            let node_bin = std::env::var_os("RISTRETTO_NODE_BIN")
                .map_or_else(|| PathBuf::from("node"), PathBuf::from);
            let ok = Command::new(&node_bin)
                .args([
                    "-e",
                    "process.exit(typeof WebAssembly.Suspending === 'function' ? 0 : 1)",
                ])
                .status()
                .is_ok_and(|s| s.success());
            ok.then_some((node_bin, script))
        })
        .clone()
}

fn run_guest_jco_node(
    node_bin: &Path,
    script: &Path,
    jdk_home: &Path,
    preopens: &[(&Path, &str)],
    guest_args: &[String],
) -> Result<GuestRunOutput> {
    let wasm_path = ensure_guest_wasm_path()?;
    let mut cmd = Command::new(node_bin);
    cmd.current_dir(workspace_root())
        .arg(script)
        .arg("--wasm")
        .arg(&wasm_path)
        .arg("--dir")
        .arg(format!("{}:/jdk", jdk_home.display()));
    for (host_path, guest_path) in preopens {
        cmd.arg("--dir")
            .arg(format!("{}:{guest_path}", host_path.display()));
    }
    if let Ok(val) = std::env::var("RISTRETTO_FAST_JIT_TRACE") {
        cmd.arg("--env")
            .arg(format!("RISTRETTO_FAST_JIT_TRACE={val}"));
    }
    cmd.arg("--").args(guest_args);
    let output = cmd
        .output()
        .map_err(|e| InternalError(format!("failed to spawn jco Node WASI runner: {e}")))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let mut host_compiled = 0u64;
    let mut host_released = 0u64;
    let mut host_compile_ms = 0.0f64;
    for line in stderr.lines().rev() {
        if let Some(rest) = line.strip_prefix("[jco-wasi-jit-host] ") {
            for tok in rest.split_whitespace() {
                if let Some(v) = tok.strip_prefix("compiled=") {
                    host_compiled = v.parse().unwrap_or(0);
                } else if let Some(v) = tok.strip_prefix("released=") {
                    host_released = v.parse().unwrap_or(0);
                } else if let Some(v) = tok.strip_prefix("compile_ms=") {
                    host_compile_ms = v.parse().unwrap_or(0.0);
                }
            }
            break;
        }
    }
    Ok(GuestRunOutput {
        exit_code: output.status.code().unwrap_or(1),
        stdout,
        stderr,
        host_compiled,
        host_released,
        host_compile_ms,
    })
}

#[test]
fn wasi_jpc_doom_sustains_50mhz() -> Result<()> {
    let Some(jar_path) = find_cached_jpc_doom_jar() else {
        eprintln!(
            "[wasi_jpc_doom] skipping: no cached jpc-doom.jar found (build via examples/jpc or web/scripts/build-runtime.mjs)"
        );
        return Ok(());
    };
    let Some((node_bin, script)) = find_jspi_node_runner() else {
        eprintln!(
            "[wasi_jpc_doom] skipping: requires Node.js >= 24 (with WebAssembly.Suspending) and web/node_modules (set RISTRETTO_NODE_BIN to override)"
        );
        return Ok(());
    };
    let jdk_home = common::java::home(JAVA_25_VERSION)?;
    let jar_dir = jar_path.parent().expect("jar parent dir");
    let jar_name = jar_path
        .file_name()
        .and_then(|s| s.to_str())
        .expect("jar file name");

    let started = Instant::now();
    let out = run_guest_jco_node(
        &node_bin,
        &script,
        &jdk_home,
        &[(jar_dir, "/jpc")],
        &[
            "--java-home".to_owned(),
            "/jdk".to_owned(),
            "--jar".to_owned(),
            format!("/jpc/{jar_name}"),
            "--headless".to_owned(),
            "--heap-mib".to_owned(),
            "256".to_owned(),
            "--".to_owned(),
            "--headless-test".to_owned(),
            "--doom".to_owned(),
        ],
    )?;
    eprintln!(
        "[wasi_jpc_doom] wall={:.2}s exit={} host_compiled={} host_released={} host_compile_ms={:.1}",
        started.elapsed().as_secs_f64(),
        out.exit_code,
        out.host_compiled,
        out.host_released,
        out.host_compile_ms,
    );
    assert_eq!(
        out.exit_code, 0,
        "WASI P3 JPC DOOM headless test failed\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.stdout, out.stderr
    );
    assert!(
        out.stdout.contains("DOOM VGA frame rendered: 640x400"),
        "DOOM did not render Mode 13h frame:\n{}",
        out.stdout
    );
    assert!(
        out.host_compiled > 0,
        "expected Wasm JIT to compile modules during DOOM"
    );
    let mhz = out
        .stdout
        .lines()
        .find_map(|line| {
            let rest = line.strip_prefix("DOOM sustained speed: ")?;
            let num = rest.split_whitespace().next()?;
            num.parse::<f64>().ok()
        })
        .ok_or_else(|| {
            InternalError(format!(
                "missing `DOOM sustained speed:` line in stdout:\n{}",
                out.stdout
            ))
        })?;
    eprintln!("[wasi_jpc_doom] MEASURED SUSTAINED SPEED: {mhz:.2} MHz");
    assert!(
        mhz > 50.0,
        "expected DOOM sustained speed > 50.0 MHz in WASI P3 Wasm JIT, got {mhz:.2} MHz"
    );
    Ok(())
}

#[test]
fn wasi_jpc_doom_gui_sustains_35fps() -> Result<()> {
    let Some(jar_path) = find_cached_jpc_doom_jar() else {
        eprintln!("[wasi_jpc_doom_gui] skipping: no cached jpc-doom.jar found");
        return Ok(());
    };
    let Some((node_bin, script)) = find_jspi_node_runner() else {
        eprintln!(
            "[wasi_jpc_doom_gui] skipping: requires Node.js >= 24 (with WebAssembly.Suspending) and web/node_modules (set RISTRETTO_NODE_BIN to override)"
        );
        return Ok(());
    };
    let jdk_home = common::java::home(JAVA_25_VERSION)?;
    let jar_dir = jar_path.parent().expect("jar parent dir");
    let jar_name = jar_path
        .file_name()
        .and_then(|s| s.to_str())
        .expect("jar file name");

    let mut preopens: Vec<(&Path, &str)> = vec![(jar_dir, "/jpc")];
    let fonts_dir = Path::new("/usr/share/fonts");
    if fonts_dir.exists() {
        preopens.push((fonts_dir, "/usr/share/fonts"));
    }

    let started = Instant::now();
    let out = run_guest_jco_node(
        &node_bin,
        &script,
        &jdk_home,
        &preopens,
        &[
            "--java-home".to_owned(),
            "/jdk".to_owned(),
            "--jar".to_owned(),
            format!("/jpc/{jar_name}"),
            "--heap-mib".to_owned(),
            "256".to_owned(),
            "--suite".to_owned(),
            "jpc_gui_fps".to_owned(),
        ],
    )?;
    eprintln!(
        "[wasi_jpc_doom_gui] wall={:.2}s exit={} host_compiled={} host_released={} host_compile_ms={:.1}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        started.elapsed().as_secs_f64(),
        out.exit_code,
        out.host_compiled,
        out.host_released,
        out.host_compile_ms,
        out.stdout,
        out.stderr,
    );
    assert_eq!(out.exit_code, 0, "WASI P3 GUI DOOM benchmark failed");
    let summary = out
        .stdout
        .lines()
        .find(|line| line.starts_with("WASI_GUI_DOOM_SUMMARY:"))
        .ok_or_else(|| InternalError(format!("missing summary line:\n{}", out.stdout)))?;
    let avg_mhz = summary
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("avgMhz="))
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.0);
    let true_fps = summary
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("trueFps="))
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.0);
    assert!(
        avg_mhz > 50.0,
        "expected WASI P3 GUI DOOM > 50.0 MHz, got {avg_mhz:.2} MHz ({summary})"
    );
    assert!(
        true_fps >= 35.0,
        "expected WASI P3 GUI DOOM >= 35.0 fps, got {true_fps:.2} fps ({summary})"
    );
    Ok(())
}
