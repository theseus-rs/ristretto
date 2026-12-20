//! End-to-end Rust `wasmtime` embedder harness executing `ristretto_vm` (`wasm32-wasip1`) with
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
//! 4. Headless JPC x86 Shareware DOOM v1.9 benchmark verifying Mode 13h rendering and sustained
//!    `>= 30.0 MHz` throughput under Wasm JIT.
#![cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
#![expect(
    clippy::cast_possible_truncation,
    clippy::expect_used,
    clippy::panic_in_result_fn,
    clippy::too_many_lines,
    reason = "integration test harness embeds Wasmtime and drives full guest VM runs"
)]

mod common;

use ristretto_classloader::JAVA_25_VERSION;
use ristretto_vm::Error::InternalError;
use ristretto_vm::Result;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use wasmtime::{
    Caller, Config, Engine, Extern, FuncType, Instance, Linker, Memory, Module, OptLevel, Ref,
    Store, Table, Tag, TagType, ValType,
};
use wasmtime_wasi::p1::{self, WasiP1Ctx};
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;
use wasmtime_wasi::{FsPerms, WasiCtxBuilder};

const TABLE_GROWTH_BATCH: u64 = 256;

struct HostState {
    wasi: WasiP1Ctx,
    exc_tag: Option<Tag>,
    memory: Option<Memory>,
    table: Option<Table>,
    free_slots: Vec<u32>,
    compiled_count: u64,
    released_count: u64,
    compile_ns: u64,
}

struct CompiledGuest {
    engine: Engine,
    module: Module,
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
    let mut cmd = Command::new("cargo");
    cmd.current_dir(&root)
        .env(
            "RUSTFLAGS",
            "-C link-arg=-zstack-size=8388608 -C link-arg=--export-table -C link-arg=--growable-table",
        )
        .args([
            "build",
            "--release",
            "--target",
            "wasm32-wasip1",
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
    let target_dir =
        std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from);
    let wasm_path = target_dir.join("wasm32-wasip1/release/examples/wasm_jit_guest.wasm");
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
    if let Some(compiled) = COMPILED.get() {
        return Ok(compiled);
    }
    let wasm_path = ensure_guest_wasm_path()?;
    let mut config = Config::new();
    config.wasm_simd(true);
    config.wasm_tail_call(true);
    config.wasm_exceptions(true);
    config.memory_may_move(false);
    config.cranelift_opt_level(OptLevel::Speed);
    let engine =
        Engine::new(&config).map_err(|e| InternalError(format!("wasmtime engine error: {e}")))?;
    let module = Module::from_file(&engine, &wasm_path)
        .map_err(|e| InternalError(format!("wasmtime compile guest error: {e}")))?;
    let _ = COMPILED.set(CompiledGuest { engine, module });
    Ok(COMPILED.get().expect("compiled guest initialized"))
}

fn write_host_error(
    caller: &mut Caller<'_, HostState>,
    memory: Memory,
    err_ptr: u32,
    err_cap: u32,
    err_len_out: u32,
    msg: &str,
) {
    let bytes = msg.as_bytes();
    let copy_len = bytes.len().min(err_cap as usize);
    let slice = bytes.get(..copy_len).unwrap_or(bytes);
    let _ = memory.write(&mut *caller, err_ptr as usize, slice);
    let len_bytes = (copy_len as u32).to_le_bytes();
    let _ = memory.write(&mut *caller, err_len_out as usize, &len_bytes);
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
            wasi: wasi_builder.build_p1(),
            exc_tag: None,
            memory: None,
            table: None,
            free_slots: Vec::new(),
            compiled_count: 0,
            released_count: 0,
            compile_ns: 0,
        },
    );
    let tag_ty = TagType::new(FuncType::new(&guest.engine, [ValType::I64], []));
    let exc_tag = Tag::new(&mut store, &tag_ty)
        .map_err(|e| InternalError(format!("wasmtime tag creation failed: {e}")))?;
    store.data_mut().exc_tag = Some(exc_tag);

    let mut linker: Linker<HostState> = Linker::new(&guest.engine);
    p1::add_to_linker_sync(&mut linker, |state: &mut HostState| &mut state.wasi)
        .map_err(|e| InternalError(format!("wasi linker error: {e}")))?;

    linker
        .func_wrap(
            "ristretto_jit",
            "compile",
            |mut caller: Caller<'_, HostState>,
             wasm_ptr: u32,
             wasm_len: u32,
             err_ptr: u32,
             err_cap: u32,
             err_len_out: u32|
             -> u32 {
                let started = Instant::now();
                let memory = if let Some(m) = caller.data().memory {
                    m
                } else {
                    let Some(m) = caller.get_export("memory").and_then(Extern::into_memory) else {
                        return u32::MAX;
                    };
                    caller.data_mut().memory = Some(m);
                    m
                };
                let table = if let Some(t) = caller.data().table {
                    t
                } else {
                    let Some(t) = caller
                        .get_export("__indirect_function_table")
                        .and_then(Extern::into_table)
                    else {
                        write_host_error(
                            &mut caller,
                            memory,
                            err_ptr,
                            err_cap,
                            err_len_out,
                            "missing exported __indirect_function_table",
                        );
                        return u32::MAX;
                    };
                    caller.data_mut().table = Some(t);
                    t
                };
                let mut wasm_bytes = vec![0u8; wasm_len as usize];
                if let Err(err) = memory.read(&caller, wasm_ptr as usize, &mut wasm_bytes) {
                    write_host_error(
                        &mut caller,
                        memory,
                        err_ptr,
                        err_cap,
                        err_len_out,
                        &format!("memory.read failed: {err}"),
                    );
                    return u32::MAX;
                }
                let jit_module = match Module::new(caller.engine(), &wasm_bytes) {
                    Ok(m) => m,
                    Err(err) => {
                        write_host_error(
                            &mut caller,
                            memory,
                            err_ptr,
                            err_cap,
                            err_len_out,
                            &format!("Module::new failed: {err}"),
                        );
                        return u32::MAX;
                    }
                };
                let exc_tag = caller.data().exc_tag;
                let mut imports = Vec::with_capacity(3);
                for imp in jit_module.imports() {
                    match (imp.module(), imp.name()) {
                        ("env", "memory") => imports.push(Extern::Memory(memory)),
                        ("env", "__indirect_function_table") => imports.push(Extern::Table(table)),
                        ("env", "__ristretto_exc_tag") => {
                            let Some(tag) = exc_tag else {
                                write_host_error(
                                    &mut caller,
                                    memory,
                                    err_ptr,
                                    err_cap,
                                    err_len_out,
                                    "missing shared exception tag",
                                );
                                return u32::MAX;
                            };
                            imports.push(Extern::Tag(tag));
                        }
                        (m, n) => {
                            write_host_error(
                                &mut caller,
                                memory,
                                err_ptr,
                                err_cap,
                                err_len_out,
                                &format!("unexpected JIT module import {m}.{n}"),
                            );
                            return u32::MAX;
                        }
                    }
                }
                let instance = match Instance::new(&mut caller, &jit_module, &imports) {
                    Ok(inst) => inst,
                    Err(err) => {
                        write_host_error(
                            &mut caller,
                            memory,
                            err_ptr,
                            err_cap,
                            err_len_out,
                            &format!("Instance::new failed: {err}"),
                        );
                        return u32::MAX;
                    }
                };
                let Some(func) = instance.get_func(&mut caller, "f") else {
                    write_host_error(
                        &mut caller,
                        memory,
                        err_ptr,
                        err_cap,
                        err_len_out,
                        "JIT module missing export `f`",
                    );
                    return u32::MAX;
                };
                let slot = if let Some(reused) = caller.data_mut().free_slots.pop() {
                    reused
                } else {
                    let base = match table.grow(&mut caller, TABLE_GROWTH_BATCH, Ref::Func(None)) {
                        Ok(base) => base,
                        Err(err) => {
                            write_host_error(
                                &mut caller,
                                memory,
                                err_ptr,
                                err_cap,
                                err_len_out,
                                &format!("table.grow failed: {err}"),
                            );
                            return u32::MAX;
                        }
                    };
                    let free = &mut caller.data_mut().free_slots;
                    for extra in (base + 1)..(base + TABLE_GROWTH_BATCH) {
                        free.push(extra as u32);
                    }
                    base as u32
                };
                if let Err(err) = table.set(&mut caller, u64::from(slot), Ref::Func(Some(func))) {
                    caller.data_mut().free_slots.push(slot);
                    write_host_error(
                        &mut caller,
                        memory,
                        err_ptr,
                        err_cap,
                        err_len_out,
                        &format!("table.set failed: {err}"),
                    );
                    return u32::MAX;
                }
                let data = caller.data_mut();
                let dt_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
                data.compiled_count += 1;
                data.compile_ns = data.compile_ns.saturating_add(dt_ns);
                slot
            },
        )
        .map_err(|e| InternalError(format!("link compile failed: {e}")))?;

    linker
        .func_wrap(
            "ristretto_jit",
            "release",
            |mut caller: Caller<'_, HostState>, slot: u32| {
                let table = caller.data().table.or_else(|| {
                    caller
                        .get_export("__indirect_function_table")
                        .and_then(Extern::into_table)
                });
                if let Some(table) = table {
                    let _ = table.set(&mut caller, u64::from(slot), Ref::Func(None));
                }
                let data = caller.data_mut();
                data.free_slots.push(slot);
                data.released_count += 1;
            },
        )
        .map_err(|e| InternalError(format!("link release failed: {e}")))?;

    let instance = linker
        .instantiate(&mut store, &guest.module)
        .map_err(|e| InternalError(format!("instantiate wasm_jit_guest failed: {e}")))?;
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .map_err(|e| InternalError(format!("missing _start export: {e}")))?;
    let exit_code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => {
            if let Some(exit) = err.downcast_ref::<wasmtime_wasi::I32Exit>() {
                exit.0
            } else {
                let stdout = String::from_utf8_lossy(&stdout_pipe.contents()).into_owned();
                let stderr = String::from_utf8_lossy(&stderr_pipe.contents()).into_owned();
                return Err(InternalError(format!(
                    "wasmtime trap: {err}\nstdout:\n{stdout}\nstderr:\n{stderr}"
                )));
            }
        }
    };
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
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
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

#[test]
fn wasmtime_conformance_jit_and_protected_suite() -> Result<()> {
    let jdk_home = common::java::home(JAVA_25_VERSION)?;
    let root = workspace_root();
    let support_out = compile_conformance_support(&jdk_home)?;

    let cases: &[(&str, &str)] = &[
        (
            "jit_arith_fp",
            "tests/conformance/jvms/jit_runtime/arithmetic_and_floating_point",
        ),
        (
            "jit_catch_resolution",
            "tests/conformance/jvms/jit_runtime/catch_resolution_error_propagation",
        ),
        (
            "jit_escape_identity",
            "tests/conformance/jvms/jit_runtime/escape_and_object_identity",
        ),
        (
            "jit_exception_osr",
            "tests/conformance/jvms/jit_runtime/exception_unwind_and_osr",
        ),
        (
            "jit_intrinsics",
            "tests/conformance/jvms/jit_runtime/intrinsic_edge_cases",
        ),
        (
            "jit_loops_bounds",
            "tests/conformance/jvms/jit_runtime/loop_optimizations_and_bounds",
        ),
        (
            "jit_polymorphic",
            "tests/conformance/jvms/jit_runtime/polymorphic_and_inlined_dispatch",
        ),
        (
            "jit_protected_inlining",
            "tests/conformance/jvms/jit_runtime/protected_access_inlining",
        ),
        (
            "jvms_5_4_4_protected",
            "tests/conformance/jvms/ch5_linking/s5_4_4_protected",
        ),
        (
            "jvms_6_5_arith_parity",
            "tests/conformance/jvms/ch6_instructions/s6_5_arith_edge_jit_parity",
        ),
    ];

    for (name, rel_dir) in cases {
        let src_dir = root.join(rel_dir);
        let out_dir = root.join(format!("target/wasm-jit-conformance/{name}"));
        compile_dir_all_java(
            &jdk_home,
            &src_dir,
            &out_dir,
            std::slice::from_ref(&support_out),
        )?;

        let expected = run_reference_java(&jdk_home, &[&out_dir, &support_out], "Test")?;
        let wasm_out = run_guest(
            &jdk_home,
            &[(&out_dir, "/cp"), (&support_out, "/support")],
            &[
                "--java-home".to_owned(),
                "/jdk".to_owned(),
                "--cp".to_owned(),
                "/cp".to_owned(),
                "--cp".to_owned(),
                "/support".to_owned(),
                "--main".to_owned(),
                "Test".to_owned(),
            ],
        )?;
        eprintln!(
            "[conformance:{name}] exit={} compiled={} host_compile_ms={:.1}",
            wasm_out.exit_code, wasm_out.host_compiled, wasm_out.host_compile_ms
        );
        assert_eq!(
            wasm_out.exit_code, 0,
            "conformance {name} failed:\nstdout:\n{}\nstderr:\n{}",
            wasm_out.stdout, wasm_out.stderr
        );
        assert_eq!(
            wasm_out.stdout, expected,
            "conformance {name} output mismatch vs reference JDK"
        );
        assert!(
            wasm_out.host_compiled > 0,
            "conformance {name} did not invoke Wasm JIT"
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
    let web_jar = workspace_root().join("web/public/runtime/apps/jpc-doom.jar");
    if web_jar.exists() {
        return Some(web_jar);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let jpc_dir = home.join(".ristretto/jpc");
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(jpc_dir).ok()?.flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name.starts_with("jpc-doom-")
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

#[test]
fn wasmtime_jpc_doom_sustains_30mhz() -> Result<()> {
    let Some(jar_path) = find_cached_jpc_doom_jar() else {
        eprintln!(
            "[wasmtime_jpc_doom] skipping: no cached jpc-doom.jar found (build via examples/jpc or web/scripts/build-runtime.mjs)"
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
    let out = run_guest(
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
        "[wasmtime_jpc_doom] wall={:.2}s exit={} host_compiled={} host_released={} host_compile_ms={:.1}",
        started.elapsed().as_secs_f64(),
        out.exit_code,
        out.host_compiled,
        out.host_released,
        out.host_compile_ms,
    );
    assert_eq!(out.exit_code, 0, "JPC DOOM headless test failed");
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
    eprintln!("[wasmtime_jpc_doom] MEASURED SUSTAINED SPEED: {mhz:.2} MHz");
    assert!(
        mhz >= 30.0,
        "expected DOOM sustained speed >= 30.0 MHz in Wasmtime Wasm JIT, got {mhz:.2} MHz"
    );
    Ok(())
}
