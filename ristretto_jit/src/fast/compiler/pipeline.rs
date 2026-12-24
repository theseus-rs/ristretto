//! Compilation pipeline, [`FastCompiler`] entry points, trampolines, and exception dispatch.

mod analysis;
mod ir_builder;
mod precount;
#[cfg(all(test, not(target_family = "wasm")))]
mod tests;
mod wasm_bundle;

pub(super) use analysis::{BytecodeAnalysis, has_branch_to_zero, written_local_slots};
pub(crate) use ir_builder::build_fast_ir;
#[cfg(all(test, not(target_family = "wasm")))]
pub(crate) use wasm_bundle::try_derive_fast_leaf_clif;

use wasm_bundle::build_wasm_module_bytes;

#[cfg(not(target_family = "wasm"))]
use super::ENABLE_VERIFIER;
use super::NoInline;
use super::{
    FastCompiler, FastHelpers, InlineProvider, PendingExceptionDispatch, ShadowState, i64_to_ptr,
};
#[cfg(target_family = "wasm")]
use super::{jit_cos, jit_drem, jit_frem, jit_sin};
#[cfg(not(target_family = "wasm"))]
use crate::Error::UnsupportedTargetISA;
use crate::Error::{InternalError, InvalidBlockAddress};
use crate::Result;
#[cfg(target_family = "wasm")]
use crate::fast::abi::symbols;
use crate::fast::abi::{
    FastFunction, FastIcTable, FastJitContext, FastShadowFrame, FastValueKind, FlatHeapAbi,
    MAX_FAST_CALL_DEPTH, MAX_REG_ARGS,
};
use crate::fast::arena::HelperDecls;
#[cfg(not(target_family = "wasm"))]
use crate::fast::arena::{ArenaStats, SharedJitArena};
use crate::fast::wasm_backend::{
    CompileTarget, CompiledWasmModule, Wasm32Target, WasmEmitOptions, compile_clif_to_wasm,
};
use crate::local_variables::LocalVariables;
use ahash::AHashMap;
use cranelift::codegen::ir::{BlockArg, MemFlagsData, StackSlotData, StackSlotKind, UserFuncName};
#[cfg(not(target_family = "wasm"))]
use cranelift::codegen::isa::TargetIsa;
#[cfg(not(target_family = "wasm"))]
use cranelift::codegen::settings::Flags;
use cranelift::prelude::*;
use ristretto_classfile::attributes::{Attribute, ExceptionTableEntry};
use ristretto_classfile::{ClassFile, Method};
use std::any::Any;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::Mutex;
#[cfg(target_family = "wasm")]
use std::sync::atomic::Ordering;

#[cfg(not(target_family = "wasm"))]
fn build_isa_flags(is_x86_64: bool) -> Result<Flags> {
    let mut flag_builder = settings::builder();
    let settings = [
        ("opt_level", "speed"),
        ("enable_verifier", ENABLE_VERIFIER),
        ("enable_probestack", "true"),
        ("probestack_strategy", "inline"),
        // Match `JITBuilder::with_flags`: prevent short-range colocated libcall relocations
        // (required on AArch64 and under Windows high-entropy ASLR).
        ("use_colocated_libcalls", "false"),
        // Match `JITBuilder::with_flags`: enable PIC on x86_64 so external symbol addresses use
        // GOT-relative loads (relaxed by `CompiledBlob::perform_relocations`) rather than ±2 GiB
        // RIP-relative relocations that panic under Windows high-entropy ASLR. `cranelift-jit`
        // only supports `is_pic = true` on x86_64.
        ("is_pic", if is_x86_64 { "true" } else { "false" }),
    ];
    for (name, value) in &settings {
        if flag_builder.set(name, value).is_err() {
            return Err(InternalError(
                ["unable to set jit compiler flag '", name, "'='", value, "'"].concat(),
            ));
        }
    }
    Ok(Flags::new(flag_builder))
}

/// Inter-procedural entry facts propagated from intra-module callers into a private bundled Wasm
/// callee.
#[derive(Clone, Copy, Default)]
pub(crate) struct BundleEntryFacts<'a> {
    pub(crate) is_bundled_callee: bool,
    pub(crate) non_null_mask: u64,
    pub(crate) cha_verified_mask: u64,
    pub(crate) cha_epoch_verified: bool,
    pub(crate) cha_valid_ptr: Option<usize>,
    pub(crate) skip_call_depth_check: bool,
    pub(crate) fast_leaf_map: Option<&'a AHashMap<u32, (u32, FastValueKind)>>,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "compiled IR bundle metadata carries independent function properties"
)]
pub(crate) struct BuiltFastIr {
    pub(crate) signature: Signature,
    pub(crate) module_ctx: codegen::Context,
    pub(crate) arg_kinds: Vec<FastValueKind>,
    pub(crate) return_kind: FastValueKind,
    pub(crate) ic_table: Arc<FastIcTable>,
    pub(crate) bundled_call_sites: Vec<(u32, u64, u64, bool)>,
    pub(crate) skipped_call_depth: bool,
    pub(crate) is_leaf_frame: bool,
    pub(crate) has_loops: bool,
    pub(crate) is_synchronized: bool,
}

#[cfg(not(target_family = "wasm"))]
struct CompiledFastIr {
    signature: Signature,
    module_ctx: codegen::Context,
    alignment: u64,
    code_bytes: usize,
    arg_kinds: Vec<FastValueKind>,
    return_kind: FastValueKind,
    ic_table: Arc<FastIcTable>,
}

/// Computes the call-depth budget units charged per activation of a compiled method based on its
/// native stack-slot footprint.
///
/// Methods with small stack slots cost 1 unit (preserving the full [`MAX_FAST_CALL_DEPTH`] = 1536
/// recursion depth). Methods with large shadow root buffers or wide call-argument buffers charge
/// 1 extra unit per 2 KiB of stack slots so unbounded recursion throws `StackOverflowError` well
/// before exhausting native or browser WebAssembly stacks.
#[must_use]
fn frame_depth_cost(shadow_capacity: usize, max_call_args: usize) -> u32 {
    let frame_slot_bytes = usize::try_from(FastShadowFrame::SIZE).unwrap_or(0)
        + shadow_capacity.saturating_mul(8)
        + max_call_args.saturating_mul(8);
    u32::try_from(1 + (frame_slot_bytes / 2048))
        .unwrap_or(MAX_FAST_CALL_DEPTH)
        .min(MAX_FAST_CALL_DEPTH)
}

impl FastCompiler {
    /// Creates a new native [`FastCompiler`] for the host ISA.
    ///
    /// Enables inline stack probing (`enable_probestack = true`, `probestack_strategy = inline`),
    /// disables colocated libcalls (`use_colocated_libcalls = false`), and enables `is_pic = true`
    /// on `x86_64` so JIT code probes Windows guard pages safely without requiring `__chkstk` and
    /// relocates safely across high-entropy ASLR address spaces.
    ///
    /// # Errors
    /// Returns an error if the host ISA is unsupported or Cranelift flag setup fails.
    #[cfg(not(target_family = "wasm"))]
    pub fn new() -> Result<Self> {
        static HOST_TARGET_ISA: std::sync::OnceLock<Arc<dyn TargetIsa>> =
            std::sync::OnceLock::new();
        let target_isa = if let Some(isa) = HOST_TARGET_ISA.get() {
            Arc::clone(isa)
        } else {
            let isa_builder = cranelift::native::builder().map_err(UnsupportedTargetISA)?;
            let flags = build_isa_flags(cfg!(target_arch = "x86_64"))?;
            let target_isa = isa_builder.finish(flags)?;
            if !matches!(target_isa.name(), "x64" | "aarch64" | "riscv64") {
                return Err(UnsupportedTargetISA(
                    "fast JIT compilation is only supported on x64, aarch64, and riscv64",
                ));
            }
            Arc::clone(HOST_TARGET_ISA.get_or_init(|| target_isa))
        };
        Ok(Self {
            target_isa,
            arena_slot: Arc::new(Mutex::new(None)),
            stats: Arc::new(ArenaStats::default()),
        })
    }

    /// Creates a new WebAssembly [`FastCompiler`] backed by `wasm_host`.
    ///
    /// # Errors
    /// Returns an error if Wasm ISA setup fails.
    #[cfg(target_family = "wasm")]
    pub fn with_wasm_host(wasm_host: Arc<dyn crate::fast::abi::WasmJitHost>) -> Result<Self> {
        let tier1_target = Wasm32Target::for_tier(false)?;
        let tier2_target = Wasm32Target::for_tier(true)?;
        let helper_decls = HelperDecls::for_target(CompileTarget::Wasm32(&tier1_target))?;
        Ok(Self {
            wasm_host,
            tier1_target,
            tier2_target,
            helper_decls,
            stats: Arc::new(crate::fast::arena::ArenaStats::default()),
        })
    }

    #[cfg(target_family = "wasm")]
    fn wasm_helper_slot_map(
        &self,
        helper_symbols: &[(&str, *const u8)],
    ) -> AHashMap<&'static str, u32> {
        let mut slots = build_helper_slot_map(
            &self.helper_decls,
            helper_symbols
                .iter()
                .map(|&(name, ptr)| (name, ptr as usize as u32)),
        );
        slots
            .entry(symbols::FREM)
            .or_insert(jit_frem as *const () as usize as u32);
        slots
            .entry(symbols::DREM)
            .or_insert(jit_drem as *const () as usize as u32);
        slots
            .entry(symbols::SIN)
            .or_insert(jit_sin as *const () as usize as u32);
        slots
            .entry(symbols::COS)
            .or_insert(jit_cos as *const () as usize as u32);
        slots
    }

    #[cfg(not(target_family = "wasm"))]
    fn get_or_init_arena(
        &self,
        helper_symbols: &[(&str, *const u8)],
    ) -> Result<Arc<SharedJitArena>> {
        let mut slot = self
            .arena_slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = slot.as_ref() {
            if existing.matches_symbols(helper_symbols) {
                return Ok(Arc::clone(existing));
            }
            // Fallback for callers that reuse a single `FastCompiler` with different mock helper
            // symbol pointers (e.g. unit tests); keep the primary shared arena intact.
            return Ok(Arc::new(SharedJitArena::new(
                &self.target_isa,
                helper_symbols,
                Arc::clone(&self.stats),
            )?));
        }
        let arena = Arc::new(SharedJitArena::new(
            &self.target_isa,
            helper_symbols,
            Arc::clone(&self.stats),
        )?);
        *slot = Some(Arc::clone(&arena));
        Ok(arena)
    }

    /// Returns the first reason `method` is ineligible for fast JIT compilation, or `None` if it
    /// is eligible.
    #[must_use]
    pub fn rejection_in(
        class_file: &ClassFile<'_>,
        method: &Method,
    ) -> Option<crate::CompilationRejection> {
        crate::rejection_in(class_file, method)
    }

    /// Returns `true` if `method` is eligible for production flat-heap native compilation.
    #[must_use]
    pub fn can_compile(class_file: &ClassFile<'_>, method: &Method) -> bool {
        Self::rejection_in(class_file, method).is_none()
    }

    /// Returns `true` if `method` contains at least one backward branch (loop).
    #[must_use]
    pub fn has_loop(method: &Method) -> bool {
        method.attributes.iter().any(|attr| {
            if let Attribute::Code { code, .. } = attr {
                code.iter()
                    .any(|ins| ins.branch_offsets().any(|offset| offset <= 0))
            } else {
                false
            }
        })
    }

    /// Compiles `method` into a flat-heap [`FastFunction`] with inline TLAB/barrier/IC fast paths.
    ///
    /// # Errors
    /// Returns an error if the bytecode is unsupported or Cranelift compilation fails.
    pub fn compile(
        &self,
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        heap: FlatHeapAbi,
        helper_symbols: &[(&str, *const u8)],
    ) -> Result<FastFunction> {
        self.compile_with_inliner(
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            helper_symbols,
            &NoInline,
        )
    }

    /// Compiles `method` into a flat-heap [`FastFunction`], recursively inlining eligible hot
    /// callees supplied by `inliner` up to `MAX_INLINE_DEPTH`.
    ///
    /// IR lowering, verification, and Cranelift machine-code generation run completely lock-free;
    /// the shared `SharedJitArena` mutex is acquired only briefly to publish and finalize the
    /// emitted machine code into executable arena pages.
    ///
    /// # Errors
    /// Returns an error if the bytecode is unsupported or Cranelift compilation fails.
    #[cfg(not(target_family = "wasm"))]
    pub fn compile_with_inliner(
        &self,
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        heap: FlatHeapAbi,
        helper_symbols: &[(&str, *const u8)],
        inliner: &dyn InlineProvider,
    ) -> Result<FastFunction> {
        let arena = self.get_or_init_arena(helper_symbols)?;
        let compiled = compile_to_ir_and_code(
            self.target_isa.as_ref(),
            arena.helper_decls(),
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            None,
        )?;
        let compiled_code = compiled
            .module_ctx
            .compiled_code()
            .ok_or_else(|| InternalError("missing compiled code buffer".to_owned()))?;
        let code = arena.publish_compiled_function(
            &compiled.signature,
            &compiled.module_ctx.func,
            compiled.alignment,
            compiled_code.code_buffer(),
            compiled_code.buffer.relocs(),
        )?;

        let tier = if inliner.is_mega_specialized() {
            if inliner.mega_profile_threshold().is_none() {
                4
            } else {
                3
            }
        } else if inliner.is_tier2()
            || (inliner.use_wide_inline_budget() && !compiled.ic_table.needs_t1_promotion())
        {
            2
        } else {
            1
        };
        Ok(FastFunction::new(
            code,
            compiled.code_bytes,
            compiled.arg_kinds,
            compiled.return_kind,
            compiled.ic_table,
            arena,
        )
        .with_tier(tier))
    }

    /// Compiles `method` into a live WebAssembly [`FastFunction`] via the configured
    /// [`WasmJitHost`](crate::fast::abi::WasmJitHost).
    ///
    /// # Errors
    /// Returns an error if the bytecode is unsupported, Wasm lowering fails, or host
    /// module compilation fails.
    #[cfg(target_family = "wasm")]
    pub fn compile_with_inliner(
        &self,
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        heap: FlatHeapAbi,
        helper_symbols: &[(&str, *const u8)],
        inliner: &dyn InlineProvider,
    ) -> Result<FastFunction> {
        let is_tier2 = inliner.is_tier2();
        // Both `tier1_target` and `tier2_target` run Cranelift's `egraph_pass` (`OptLevel::Speed`,
        // which sees `readonly` `MemFlags` before lowering erases them); `tier2_target` additionally
        // enables `egraph_pass` above 4096 insts and constant-jump forwarding for inlined booleans.
        let wasm_target = if is_tier2 {
            &self.tier2_target
        } else {
            &self.tier1_target
        };
        let helper_slots = self.wasm_helper_slot_map(helper_symbols);
        let (wasm_bytes, arg_kinds, return_kind, ic_table) = build_wasm_module_bytes(
            wasm_target,
            &self.helper_decls,
            &helper_slots,
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            false,
        )?;
        let table_slot = self
            .wasm_host
            .compile_module(&wasm_bytes)
            .map_err(InternalError)?;
        self.stats
            .compiled_functions
            .fetch_add(1, Ordering::Relaxed);
        let tier = if inliner.is_mega_specialized() || inliner.has_bundled_mega_callee() {
            match inliner.mega_profile_threshold() {
                None => 4,
                Some(t)
                    if t == crate::fast::CallIcMega::MEGA_PROFILE_WASM_PHASE_SHIFT_THRESHOLD =>
                {
                    4
                }
                Some(_) => 3,
            }
        } else if is_tier2 {
            2
        } else {
            1
        };
        Ok(FastFunction::new_wasm(
            table_slot,
            wasm_bytes.len(),
            arg_kinds,
            return_kind,
            ic_table,
            Arc::clone(&self.wasm_host),
        )
        .with_tier(tier))
    }

    /// Compiles `method` into standalone WebAssembly binary bytes (`.wasm`) without requiring a
    /// live `wasm32` runtime.
    ///
    /// Available on all targets so native unit/integration tests can cross-compile JVM bytecode
    /// to WebAssembly, validate it with `wasmparser`, and execute it inside `wasmtime`.
    ///
    /// # Errors
    /// Returns an error if the bytecode is unsupported or Wasm lowering fails.
    pub fn compile_wasm_bytes_with_inliner(
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        heap: FlatHeapAbi,
        helper_slots: &[(&str, u32)],
        inliner: &dyn InlineProvider,
        enable_exc_tag: bool,
    ) -> Result<CompiledWasmModule> {
        let is_tier2 = inliner.is_tier2();
        let wasm_target = Wasm32Target::for_tier(is_tier2)?;
        let helper_decls = HelperDecls::for_target(CompileTarget::Wasm32(&wasm_target))?;
        let slot_map = build_helper_slot_map(&helper_decls, helper_slots.iter().copied());
        let (wasm_bytes, arg_kinds, return_kind, ic_table) = build_wasm_module_bytes(
            &wasm_target,
            &helper_decls,
            &slot_map,
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            enable_exc_tag,
        )?;
        Ok(CompiledWasmModule {
            wasm_bytes,
            arg_kinds,
            return_kind,
            ic_table,
            tier: if is_tier2 { 2 } else { 1 },
        })
    }

    /// Compiles an OSR entry point into standalone WebAssembly binary bytes (`.wasm`).
    ///
    /// # Errors
    /// Returns an error if `osr_bci` is invalid or Wasm lowering fails.
    pub fn compile_wasm_osr_bytes(
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        osr_bci: usize,
        local_kinds: &[FastValueKind],
        heap: FlatHeapAbi,
        helper_slots: &[(&str, u32)],
        inliner: &dyn InlineProvider,
        enable_exc_tag: bool,
    ) -> Result<CompiledWasmModule> {
        let is_tier2 = inliner.is_tier2();
        let wasm_target = Wasm32Target::for_tier(is_tier2)?;
        let helper_decls = HelperDecls::for_target(CompileTarget::Wasm32(&wasm_target))?;
        let mut built = build_fast_ir(
            CompileTarget::Wasm32(&wasm_target),
            &helper_decls,
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            Some((osr_bci, local_kinds)),
            None,
            BundleEntryFacts::default(),
        )?;
        let slot_map = build_helper_slot_map(&helper_decls, helper_slots.iter().copied());
        let wasm_bytes = compile_clif_to_wasm(
            &mut built.module_ctx,
            &wasm_target,
            &helper_decls,
            &slot_map,
            WasmEmitOptions {
                enable_exc_tag,
                ..WasmEmitOptions::default()
            },
        )?;
        Ok(CompiledWasmModule {
            wasm_bytes,
            arg_kinds: built.arg_kinds,
            return_kind: built.return_kind,
            ic_table: built.ic_table,
            tier: if is_tier2 { 2 } else { 1 },
        })
    }

    /// Compiles a sync-intrinsic trampoline into standalone WebAssembly binary bytes (`.wasm`).
    ///
    /// # Errors
    /// Returns an error if IR verification or Wasm lowering fails.
    pub fn compile_wasm_sync_intrinsic_trampoline_bytes(
        arg_kinds: Vec<FastValueKind>,
        return_kind: FastValueKind,
        desc_ptr: usize,
        owner: Arc<dyn Any + Send + Sync>,
        helper_slots: &[(&str, u32)],
        enable_exc_tag: bool,
    ) -> Result<CompiledWasmModule> {
        let wasm_target = Wasm32Target::for_tier(false)?;
        let target = CompileTarget::Wasm32(&wasm_target);
        let helper_decls = HelperDecls::for_target(target)?;
        let (_signature, mut module_ctx) = build_sync_intrinsic_trampoline_ir(
            target,
            &helper_decls,
            arg_kinds.len(),
            desc_ptr,
            false,
        )?;
        let slot_map = build_helper_slot_map(&helper_decls, helper_slots.iter().copied());
        let wasm_bytes = compile_clif_to_wasm(
            &mut module_ctx,
            &wasm_target,
            &helper_decls,
            &slot_map,
            WasmEmitOptions {
                enable_exc_tag,
                ..WasmEmitOptions::default()
            },
        )?;
        let ic_table = Arc::new(FastIcTable::with_extended(
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            Vec::new(),
        ));
        ic_table.retain_owner(owner);
        Ok(CompiledWasmModule {
            wasm_bytes,
            arg_kinds,
            return_kind,
            ic_table,
            tier: 1,
        })
    }

    /// Compiles an On-Stack Replacement (OSR) loop-header entry point for `method` starting at
    /// bytecode offset `osr_bci` (which must have an empty JVM operand stack).
    ///
    /// The compiled function takes `(ctx: *mut FastJitContext, locals_ptr: *const u64) -> u64`,
    /// loads all live JVM local slots from `locals_ptr` according to `local_kinds`, jumps directly
    /// into `osr_bci`, and returns the method's final return value (or records any pending exception).
    ///
    /// # Errors
    /// Returns an error if `osr_bci` is not a valid empty-stack block header, `method` is
    /// synchronized/unsupported, or Cranelift compilation fails.
    #[cfg(not(target_family = "wasm"))]
    pub fn compile_osr(
        &self,
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        osr_bci: usize,
        local_kinds: &[FastValueKind],
        heap: FlatHeapAbi,
        helper_symbols: &[(&str, *const u8)],
        inliner: &dyn InlineProvider,
    ) -> Result<FastFunction> {
        let arena = self.get_or_init_arena(helper_symbols)?;
        let compiled = compile_to_ir_and_code(
            self.target_isa.as_ref(),
            arena.helper_decls(),
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            Some((osr_bci, local_kinds)),
        )?;
        let compiled_code = compiled
            .module_ctx
            .compiled_code()
            .ok_or_else(|| InternalError("missing compiled OSR code buffer".to_owned()))?;
        let code = arena.publish_compiled_function(
            &compiled.signature,
            &compiled.module_ctx.func,
            compiled.alignment,
            compiled_code.code_buffer(),
            compiled_code.buffer.relocs(),
        )?;

        Ok(FastFunction::new(
            code,
            compiled.code_bytes,
            compiled.arg_kinds,
            compiled.return_kind,
            compiled.ic_table,
            arena,
        ))
    }

    /// Compiles an On-Stack Replacement (OSR) loop-header entry point for `method` starting at
    /// bytecode offset `osr_bci` into a live WebAssembly [`FastFunction`].
    ///
    /// # Errors
    /// Returns an error if `osr_bci` is invalid, Wasm lowering fails, or host module compilation fails.
    #[cfg(target_family = "wasm")]
    pub fn compile_osr(
        &self,
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        osr_bci: usize,
        local_kinds: &[FastValueKind],
        heap: FlatHeapAbi,
        helper_symbols: &[(&str, *const u8)],
        inliner: &dyn InlineProvider,
    ) -> Result<FastFunction> {
        let is_tier2 = inliner.is_tier2();
        // OSR only triggers for very hot loops (>5,000 backedges), so always run Cranelift's
        // full Tier-2 `egraph_pass` on `wasm32` even when invoked from a Tier-1 inline provider.
        let _ = is_tier2;
        let wasm_target = &self.tier2_target;
        let mut built = build_fast_ir(
            CompileTarget::Wasm32(wasm_target),
            &self.helper_decls,
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            Some((osr_bci, local_kinds)),
            None,
            BundleEntryFacts::default(),
        )?;
        let helper_slots = self.wasm_helper_slot_map(helper_symbols);
        let wasm_bytes = compile_clif_to_wasm(
            &mut built.module_ctx,
            wasm_target,
            &self.helper_decls,
            &helper_slots,
            WasmEmitOptions {
                enable_exc_tag: false,
                ..WasmEmitOptions::default()
            },
        )?;
        let table_slot = self
            .wasm_host
            .compile_module(&wasm_bytes)
            .map_err(InternalError)?;
        self.stats
            .compiled_functions
            .fetch_add(1, Ordering::Relaxed);
        Ok(FastFunction::new_wasm(
            table_slot,
            wasm_bytes.len(),
            built.arg_kinds,
            built.return_kind,
            built.ic_table,
            Arc::clone(&self.wasm_host),
        ))
    }

    /// Compiles a generic fast-JIT trampoline for any synchronous (or `FastSync`) VM intrinsic.
    ///
    /// Exposes the standard fast-JIT ABI (`(ctx, a0..a_{k-1}) -> i64` for `k <= MAX_REG_ARGS`, or
    /// `(ctx, args_ptr) -> i64` for `k > MAX_REG_ARGS`), packs register arguments onto a stack
    /// slot when `1 <= k <= MAX_REG_ARGS` (or forwards `args_ptr` directly with zero copies for
    /// `k > MAX_REG_ARGS`), and invokes `symbols::CALL_SYNC_INTRINSIC(ctx, desc_ptr, args_ptr)`.
    ///
    /// `owner` is pinned inside the trampoline's [`FastIcTable`] so `desc_ptr` stays valid for as
    /// long as the returned [`FastFunction`] or any inline cache referencing it remains alive.
    ///
    /// # Errors
    /// Returns an error if Cranelift IR verification, compilation, or arena publishing fails.
    #[cfg(not(target_family = "wasm"))]
    pub fn compile_sync_intrinsic_trampoline(
        &self,
        arg_kinds: Vec<FastValueKind>,
        return_kind: FastValueKind,
        desc_ptr: usize,
        owner: Arc<dyn Any + Send + Sync>,
        helper_symbols: &[(&str, *const u8)],
    ) -> Result<FastFunction> {
        self.compile_sync_intrinsic_trampoline_inner(
            arg_kinds,
            return_kind,
            desc_ptr,
            owner,
            helper_symbols,
            false,
        )
    }

    /// Compiles a fast-JIT trampoline for `java/lang/Object.hashCode()I` or
    /// `java/lang/System.identityHashCode(Ljava/lang/Object;)I` that reads an already-initialized
    /// 36-bit identity ID straight out of `ObjectHeader::mark_word` in 5 instructions with zero
    /// FFI calls, falling back to `CALL_SYNC_INTRINSIC` only on first hash allocation.
    ///
    /// # Errors
    /// Returns an error if Cranelift IR verification, compilation, or arena publishing fails.
    #[cfg(not(target_family = "wasm"))]
    pub fn compile_identity_hash_trampoline(
        &self,
        arg_kinds: Vec<FastValueKind>,
        return_kind: FastValueKind,
        desc_ptr: usize,
        owner: Arc<dyn Any + Send + Sync>,
        helper_symbols: &[(&str, *const u8)],
    ) -> Result<FastFunction> {
        self.compile_sync_intrinsic_trampoline_inner(
            arg_kinds,
            return_kind,
            desc_ptr,
            owner,
            helper_symbols,
            true,
        )
    }

    #[cfg(not(target_family = "wasm"))]
    fn compile_sync_intrinsic_trampoline_inner(
        &self,
        arg_kinds: Vec<FastValueKind>,
        return_kind: FastValueKind,
        desc_ptr: usize,
        owner: Arc<dyn Any + Send + Sync>,
        helper_symbols: &[(&str, *const u8)],
        identity_hash_fast_path: bool,
    ) -> Result<FastFunction> {
        let arena = self.get_or_init_arena(helper_symbols)?;
        let target_isa = self.target_isa.as_ref();
        let (signature, mut module_ctx) = build_sync_intrinsic_trampoline_ir(
            CompileTarget::Native(target_isa),
            arena.helper_decls(),
            arg_kinds.len(),
            desc_ptr,
            identity_hash_fast_path,
        )?;

        let mut ctrl_plane = codegen::control::ControlPlane::default();
        let (alignment, code_bytes) = {
            let compiled = module_ctx
                .compile(target_isa, &mut ctrl_plane)
                .map_err(|error| {
                    InternalError(format!(
                        "fast JIT sync-intrinsic trampoline compilation failed: {error:?}"
                    ))
                })?;
            (
                u64::from(compiled.buffer.min_alignment),
                compiled.code_buffer().len(),
            )
        };
        let compiled_code = module_ctx
            .compiled_code()
            .ok_or_else(|| InternalError("missing compiled trampoline code buffer".to_owned()))?;
        let code = arena.publish_compiled_function(
            &signature,
            &module_ctx.func,
            alignment,
            compiled_code.code_buffer(),
            compiled_code.buffer.relocs(),
        )?;

        let ic_table = Arc::new(FastIcTable::with_extended(
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            Vec::new(),
        ));
        ic_table.retain_owner(owner);
        Ok(FastFunction::new(
            code,
            code_bytes,
            arg_kinds,
            return_kind,
            ic_table,
            arena,
        ))
    }

    /// Compiles a generic fast-JIT trampoline for any synchronous (or `FastSync`) VM intrinsic
    /// into a live WebAssembly [`FastFunction`].
    ///
    /// # Errors
    /// Returns an error if IR verification, Wasm lowering, or host module compilation fails.
    #[cfg(target_family = "wasm")]
    pub fn compile_sync_intrinsic_trampoline(
        &self,
        arg_kinds: Vec<FastValueKind>,
        return_kind: FastValueKind,
        desc_ptr: usize,
        owner: Arc<dyn Any + Send + Sync>,
        helper_symbols: &[(&str, *const u8)],
    ) -> Result<FastFunction> {
        self.compile_sync_intrinsic_trampoline_inner(
            arg_kinds,
            return_kind,
            desc_ptr,
            owner,
            helper_symbols,
            false,
        )
    }

    /// Compiles a WebAssembly fast-JIT trampoline for `java/lang/Object.hashCode()I` or
    /// `java/lang/System.identityHashCode(Ljava/lang/Object;)I` with a 5-instruction inline
    /// `ObjectHeader::mark_word` fast path and cold fallback to `CALL_SYNC_INTRINSIC`.
    ///
    /// # Errors
    /// Returns an error if IR verification, Wasm lowering, or host module compilation fails.
    #[cfg(target_family = "wasm")]
    pub fn compile_identity_hash_trampoline(
        &self,
        arg_kinds: Vec<FastValueKind>,
        return_kind: FastValueKind,
        desc_ptr: usize,
        owner: Arc<dyn Any + Send + Sync>,
        helper_symbols: &[(&str, *const u8)],
    ) -> Result<FastFunction> {
        self.compile_sync_intrinsic_trampoline_inner(
            arg_kinds,
            return_kind,
            desc_ptr,
            owner,
            helper_symbols,
            true,
        )
    }

    #[cfg(target_family = "wasm")]
    fn compile_sync_intrinsic_trampoline_inner(
        &self,
        arg_kinds: Vec<FastValueKind>,
        return_kind: FastValueKind,
        desc_ptr: usize,
        owner: Arc<dyn Any + Send + Sync>,
        helper_symbols: &[(&str, *const u8)],
        identity_hash_fast_path: bool,
    ) -> Result<FastFunction> {
        let (_signature, mut module_ctx) = build_sync_intrinsic_trampoline_ir(
            CompileTarget::Wasm32(&self.tier1_target),
            &self.helper_decls,
            arg_kinds.len(),
            desc_ptr,
            identity_hash_fast_path,
        )?;
        let helper_slots = self.wasm_helper_slot_map(helper_symbols);
        let wasm_bytes = compile_clif_to_wasm(
            &mut module_ctx,
            &self.tier1_target,
            &self.helper_decls,
            &helper_slots,
            WasmEmitOptions {
                enable_exc_tag: false,
                ..WasmEmitOptions::default()
            },
        )?;
        let table_slot = self
            .wasm_host
            .compile_module(&wasm_bytes)
            .map_err(InternalError)?;
        self.stats
            .compiled_functions
            .fetch_add(1, Ordering::Relaxed);
        let ic_table = Arc::new(FastIcTable::with_extended(
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            Vec::new(),
        ));
        ic_table.retain_owner(owner);
        Ok(FastFunction::new_wasm(
            table_slot,
            wasm_bytes.len(),
            arg_kinds,
            return_kind,
            ic_table,
            Arc::clone(&self.wasm_host),
        ))
    }
}

fn build_helper_slot_map<'a>(
    helper_decls: &HelperDecls,
    entries: impl IntoIterator<Item = (&'a str, u32)>,
) -> AHashMap<&'static str, u32> {
    let mut map: AHashMap<&'static str, u32> = AHashMap::default();
    for (name, slot) in entries {
        for idx in 0..64u32 {
            let Some(canonical) = helper_decls.symbol_name(idx) else {
                break;
            };
            if canonical == name {
                map.insert(canonical, slot);
                break;
            }
        }
    }
    map
}

fn build_sync_intrinsic_trampoline_ir(
    target: CompileTarget<'_>,
    helper_decls: &HelperDecls,
    arity: usize,
    desc_ptr: usize,
    identity_hash_fast_path: bool,
) -> Result<(Signature, codegen::Context)> {
    let ptr_type = target.pointer_type();
    let call_conv = target.default_call_conv();

    let mut signature = Signature::new(call_conv);
    signature.params.push(AbiParam::new(ptr_type));
    if arity <= MAX_REG_ARGS {
        for _ in 0..arity {
            signature.params.push(AbiParam::new(types::I64));
        }
    } else {
        signature.params.push(AbiParam::new(ptr_type));
    }
    signature.returns.push(AbiParam::new(types::I64));

    let mut module_ctx = codegen::Context::new();
    module_ctx.func.signature = signature.clone();
    module_ctx.func.name = UserFuncName::default();

    {
        let mut fb_ctx = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut module_ctx.func, &mut fb_ctx);
        let call_sync_intrinsic = helper_decls.import_call_sync_intrinsic(builder.func);

        let entry = builder.create_block();
        builder.append_block_params_for_function_params(entry);
        builder.switch_to_block(entry);
        builder.seal_block(entry);

        let params: Vec<Value> = builder.block_params(entry).to_vec();
        let ctx_ptr = params[0];

        if identity_hash_fast_path && arity == 1 {
            let obj_raw = params[1];
            let null_blk = builder.create_block();
            let non_null_blk = builder.create_block();
            let fast_blk = builder.create_block();
            let slow_blk = builder.create_block();
            builder.set_cold_block(slow_blk);

            builder
                .ins()
                .brif(obj_raw, non_null_blk, &[], null_blk, &[]);
            builder.seal_block(null_blk);
            builder.switch_to_block(null_blk);
            let zero64 = builder.ins().iconst(types::I64, 0);
            builder.ins().return_(&[zero64]);

            builder.seal_block(non_null_blk);
            builder.switch_to_block(non_null_blk);
            let obj_ptr = if ptr_type == types::I32 {
                builder.ins().ireduce(types::I32, obj_raw)
            } else {
                obj_raw
            };
            let mark_word = builder
                .ins()
                .load(types::I64, MemFlagsData::trusted(), obj_ptr, 0);
            let hash_bit = builder
                .ins()
                .band_imm_u(mark_word, crate::fast::abi::header_bits::HASH_BIT as i64);
            builder.ins().brif(hash_bit, fast_blk, &[], slow_blk, &[]);

            builder.seal_block(fast_blk);
            builder.switch_to_block(fast_blk);
            let shifted = builder.ins().ushr_imm_u(
                mark_word,
                i64::from(crate::fast::abi::header_bits::ID_HASH_SHIFT),
            );
            let mask = builder.ins().iconst(types::I64, ((1u64 << 36) - 1) as i64);
            let id = builder.ins().band(shifted, mask);
            let hi = builder.ins().ushr_imm_u(id, 32);
            let xored = builder.ins().bxor(id, hi);
            let hash32 = builder.ins().ireduce(types::I32, xored);
            let hash64 = builder.ins().sextend(types::I64, hash32);
            builder.ins().return_(&[hash64]);

            builder.seal_block(slow_blk);
            builder.switch_to_block(slow_blk);
        }

        let desc_val = builder.ins().iconst(ptr_type, desc_ptr as i64);
        let args_ptr = if arity == 0 {
            builder.ins().iconst(ptr_type, 0)
        } else if arity <= MAX_REG_ARGS {
            let slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                (arity * 8) as u32,
                3,
            ));
            for i in 0..arity {
                builder
                    .ins()
                    .stack_store(ptr_type, params[i + 1], slot, (i * 8) as i32);
            }
            builder.ins().stack_addr(ptr_type, slot, 0)
        } else {
            params[1]
        };

        let call = builder
            .ins()
            .call(call_sync_intrinsic, &[ctx_ptr, desc_val, args_ptr]);
        let ret = builder.inst_results(call)[0];
        builder.ins().return_(&[ret]);
        builder.finalize(target.frontend_config());
    }

    if cfg!(debug_assertions)
        && let Err(errors) = codegen::verify_function(&module_ctx.func, target.flags_or_isa())
    {
        return Err(InternalError(format!(
            "fast JIT sync-intrinsic trampoline IR verification failed: {errors}"
        )));
    }
    Ok((signature, module_ctx))
}

pub(super) fn emit_exception_dispatches(
    builder: &mut FunctionBuilder<'_>,
    ctx_ptr: Value,
    class_ptr: Value,
    helpers: &FastHelpers,
    shadow: &ShadowState,
    locals: &LocalVariables,
    exception_table: &[ExceptionTableEntry],
    blocks: &AHashMap<usize, Block>,
    pending_dispatches: Vec<PendingExceptionDispatch>,
    mut on_unmatched: impl FnMut(&mut FunctionBuilder<'_>),
) -> Result<()> {
    for disp in pending_dispatches {
        if let Some(npe_blk) = disp.lazy_npe {
            builder.seal_block(npe_blk);
            builder.switch_to_block(npe_blk);
            builder.set_cold_block(npe_blk);
            let leaf_prev = shadow.spill_and_link(builder, locals, &[], &[], disp.bci)?;
            let zero_bci = builder.ins().iconst(types::I32, 0);
            builder.ins().call(helpers.throw_npe, &[ctx_ptr, zero_bci]);
            shadow.unlink_if_leaf(builder, leaf_prev);
            builder.ins().jump(disp.dispatch_block, &[]);
        }
        if let Some(aioobe_blk) = disp.lazy_aioobe {
            builder.seal_block(aioobe_blk);
            builder.switch_to_block(aioobe_blk);
            builder.set_cold_block(aioobe_blk);
            let idx = builder.block_params(aioobe_blk)[0];
            let len = builder.block_params(aioobe_blk)[1];
            let leaf_prev = shadow.spill_and_link(builder, locals, &[], &[], disp.bci)?;
            let zero_bci = builder.ins().iconst(types::I32, 0);
            builder
                .ins()
                .call(helpers.throw_aioobe, &[ctx_ptr, zero_bci, idx, len]);
            shadow.unlink_if_leaf(builder, leaf_prev);
            builder.ins().jump(disp.dispatch_block, &[]);
        }
        if let Some(arith_blk) = disp.lazy_arith {
            builder.seal_block(arith_blk);
            builder.switch_to_block(arith_blk);
            builder.set_cold_block(arith_blk);
            let leaf_prev = shadow.spill_and_link(builder, locals, &[], &[], disp.bci)?;
            let zero_bci = builder.ins().iconst(types::I32, 0);
            builder
                .ins()
                .call(helpers.throw_arith, &[ctx_ptr, zero_bci]);
            shadow.unlink_if_leaf(builder, leaf_prev);
            builder.ins().jump(disp.dispatch_block, &[]);
        }
        builder.switch_to_block(disp.dispatch_block);
        builder.set_cold_block(disp.dispatch_block);
        // Host errors (`Error::Exit`, runtime shutdown, etc.) and cooperative `wasm32` yields
        // store a small sentinel (`<= COOP_YIELD_SENTINEL`) rather than a Java Throwable pointer
        // and must unwind past all Java handlers, including `finally` (`catch_type == 0`).
        let pending = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            ctx_ptr,
            shadow.abi.ctx_pending_exception,
        );
        let is_non_java_sentinel = builder.ins().icmp_imm_u(
            IntCC::UnsignedLessThanOrEqual,
            pending,
            i64::try_from(FastJitContext::COOP_YIELD_SENTINEL).unwrap_or(2),
        );
        let host_unwind_block = builder.create_block();
        let java_dispatch_block = builder.create_block();
        builder.set_cold_block(host_unwind_block);
        builder.set_cold_block(java_dispatch_block);
        builder.ins().brif(
            is_non_java_sentinel,
            host_unwind_block,
            &[],
            java_dispatch_block,
            &[],
        );

        builder.switch_to_block(host_unwind_block);
        on_unmatched(builder);

        builder.switch_to_block(java_dispatch_block);
        let pc_u16 = u16::try_from(disp.bci).unwrap_or(u16::MAX);
        // For deduplicated shared dispatch blocks covering multiple throw sites in the same `try`
        // range, compute the union of live reference locals across all matching handlers once.
        let shared_ref_locals: Option<Vec<usize>> = disp.matching_entries.as_ref().map(|indices| {
            let mut union_refs: Vec<usize> = Vec::new();
            for &idx in indices {
                if let Some(e) = exception_table.get(idx)
                    && let Ok(live) = shadow.liveness.at(usize::from(e.handler_pc))
                {
                    for local_idx in live {
                        if !union_refs.contains(&local_idx) {
                            union_refs.push(local_idx);
                        }
                    }
                }
            }
            union_refs
        });
        let mut matched_catch_all = false;
        for entry in exception_table {
            if !entry.range_pc.contains(&pc_u16) {
                continue;
            }
            let handler_pc = usize::from(entry.handler_pc);
            let Some(&handler_block) = blocks.get(&handler_pc) else {
                return Err(InvalidBlockAddress(handler_pc));
            };
            if entry.catch_type == 0 {
                let leaf_prev = if let Some(union_refs) = &shared_ref_locals {
                    shadow.spill_and_link_for_locals(builder, locals, union_refs, disp.bci)?
                } else {
                    shadow.spill_and_link(builder, locals, &[], &[], disp.bci)?
                };
                let call = builder.ins().call(helpers.take_exception, &[ctx_ptr]);
                let raw_exc = builder.inst_results(call)[0];
                let exc = i64_to_ptr(builder, shadow.ptr_type, raw_exc);
                shadow.unlink_if_leaf(builder, leaf_prev);
                builder.ins().jump(handler_block, &[BlockArg::Value(exc)]);
                matched_catch_all = true;
                break;
            }
            let leaf_prev = if let Some(union_refs) = &shared_ref_locals {
                shadow.spill_and_link_for_locals(builder, locals, union_refs, disp.bci)?
            } else {
                shadow.spill_and_link(builder, locals, &[], &[], disp.bci)?
            };
            let catch_idx = builder
                .ins()
                .iconst(types::I32, i64::from(entry.catch_type));
            let call = builder
                .ins()
                .call(helpers.exception_matches, &[ctx_ptr, class_ptr, catch_idx]);
            let is_match = builder.inst_results(call)[0];
            shadow.unlink_if_leaf(builder, leaf_prev);
            // A negative return value signals that resolving the catch class threw an error
            // (e.g. `NoClassDefFoundError`, `IllegalAccessError`, `OutOfMemoryError`, or a host
            // error); propagate that error immediately out of this scope without consulting any
            // subsequent handlers (including catch-all `finally` blocks), matching the interpreter.
            let is_err = builder.ins().icmp_imm_s(IntCC::SignedLessThan, is_match, 0);
            let check_match = builder.create_block();
            let take_block = builder.create_block();
            let next_entry = builder.create_block();
            builder.set_cold_block(check_match);
            builder.set_cold_block(take_block);
            builder.set_cold_block(next_entry);
            builder
                .ins()
                .brif(is_err, host_unwind_block, &[], check_match, &[]);

            builder.switch_to_block(check_match);
            builder
                .ins()
                .brif(is_match, take_block, &[], next_entry, &[]);

            builder.switch_to_block(take_block);
            let take_call = builder.ins().call(helpers.take_exception, &[ctx_ptr]);
            let raw_exc = builder.inst_results(take_call)[0];
            let exc = i64_to_ptr(builder, shadow.ptr_type, raw_exc);
            builder.ins().jump(handler_block, &[BlockArg::Value(exc)]);

            builder.switch_to_block(next_entry);
        }
        if !matched_catch_all {
            on_unmatched(builder);
        }
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn compile_to_ir_and_code(
    target_isa: &dyn TargetIsa,
    helper_decls: &HelperDecls,
    class_file: &ClassFile<'_>,
    method: &Method,
    declaring_class_ptr: usize,
    method_ptr: usize,
    heap: FlatHeapAbi,
    inliner: &dyn InlineProvider,
    osr_entry: Option<(usize, &[FastValueKind])>,
) -> Result<CompiledFastIr> {
    let mut built = build_fast_ir(
        CompileTarget::Native(target_isa),
        helper_decls,
        class_file,
        method,
        declaring_class_ptr,
        method_ptr,
        heap,
        inliner,
        osr_entry,
        None,
        BundleEntryFacts::default(),
    )?;

    crate::fast::wasm_backend::optimize_shared_clif(&mut built.module_ctx, target_isa.flags())?;

    let mut ctrl_plane = codegen::control::ControlPlane::default();
    let (alignment, code_bytes) = {
        let compiled = built
            .module_ctx
            .compile(target_isa, &mut ctrl_plane)
            .map_err(|error| InternalError(format!("fast JIT compilation failed: {error:?}")))?;
        (
            u64::from(compiled.buffer.min_alignment),
            compiled.code_buffer().len(),
        )
    };

    Ok(CompiledFastIr {
        signature: built.signature,
        module_ctx: built.module_ctx,
        alignment,
        code_bytes,
        arg_kinds: built.arg_kinds,
        return_kind: built.return_kind,
        ic_table: built.ic_table,
    })
}
