//! Compilation pipeline, [`FastCompiler`] entry points, trampolines, and exception dispatch.

mod analysis;
#[cfg(all(
    test,
    not(any(
        target_family = "wasm",
        target_arch = "powerpc64",
        all(target_arch = "mips", target_endian = "little", target_os = "linux")
    ))
))]
mod calls_fields_tests;
mod ir_builder;
pub(crate) mod jsr_expand;
#[cfg(all(test, not(target_family = "wasm")))]
mod loop_if_tests;
mod precount;
#[cfg(all(
    test,
    not(any(
        target_family = "wasm",
        target_arch = "powerpc64",
        all(target_arch = "mips", target_endian = "little", target_os = "linux")
    ))
))]
mod tests;
mod wasm_bundle;

pub(super) use analysis::{BytecodeAnalysis, has_branch_to_zero, written_local_slots};
pub(crate) use ir_builder::build_fast_ir;
#[cfg(all(
    test,
    not(any(
        target_family = "wasm",
        target_arch = "powerpc64",
        all(target_arch = "mips", target_endian = "little", target_os = "linux")
    ))
))]
pub(crate) use wasm_bundle::try_derive_fast_leaf_clif;

use wasm_bundle::build_wasm_module_bytes;

#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
use super::ENABLE_VERIFIER;
use super::NoInline;
use super::{
    FastCompiler, FastHelpers, InlineProvider, PendingExceptionDispatch, ShadowState, i64_to_ptr,
};
#[cfg(target_family = "wasm")]
use super::{jit_cos, jit_drem, jit_frem, jit_sin};
#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
use crate::Error::UnsupportedTargetISA;
use crate::Error::{InternalError, InvalidBlockAddress};
use crate::Result;
#[cfg(target_family = "wasm")]
use crate::fast::abi::symbols;
use crate::fast::abi::{
    FastFunction, FastIcTable, FastJitContext, FastShadowFrame, FastValueKind, FlatHeapAbi,
    MAX_FAST_CALL_DEPTH, MAX_REG_ARGS,
};
#[cfg(not(target_family = "wasm"))]
use crate::fast::abi::{JNI_DIRECT_STATE_SIZE, JniDirectEnvLayout, JniPrimitiveKind};
use crate::fast::arena::HelperDecls;
#[cfg(not(target_family = "wasm"))]
use crate::fast::arena::{ArenaStats, SharedJitArena};
use crate::fast::mips_backend::{CompiledMipsCode, Mips32Target, compile_clif_to_mips};
use crate::fast::ppc64_backend::{
    CompiledPpc64Code, Ppc64Abi, Ppc64BeTarget, compile_clif_to_ppc64,
};
use crate::fast::wasm_backend::{
    CompileTarget, CompiledWasmModule, Wasm32Target, WasmEmitOptions, compile_clif_to_wasm,
};
use crate::local_variables::LocalVariables;
use ahash::AHashMap;
#[cfg(not(target_family = "wasm"))]
use cranelift::codegen::ir::{ArgumentExtension, ArgumentPurpose};
use cranelift::codegen::ir::{BlockArg, MemFlagsData, StackSlotData, StackSlotKind, UserFuncName};
#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
use cranelift::codegen::isa::TargetIsa;
#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
use cranelift::codegen::settings::Flags;
use cranelift::prelude::*;
use ristretto_classfile::attributes::{Attribute, ExceptionTableEntry};
use ristretto_classfile::{ClassFile, Method};
use std::any::Any;
#[cfg(target_family = "wasm")]
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
fn build_isa_flags(is_x86_64: bool, fast_tier1: bool) -> Result<Flags> {
    let mut flag_builder = settings::builder();
    let settings = [
        ("opt_level", if fast_tier1 { "none" } else { "speed" }),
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

#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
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
    #[cfg(not(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux")
    )))]
    pub fn new() -> Result<Self> {
        static HOST_TARGET_ISA: std::sync::OnceLock<Arc<dyn TargetIsa>> =
            std::sync::OnceLock::new();
        static HOST_TIER1_ISA: std::sync::OnceLock<Arc<dyn TargetIsa>> = std::sync::OnceLock::new();
        let target_isa = if let Some(isa) = HOST_TARGET_ISA.get() {
            Arc::clone(isa)
        } else {
            let isa_builder = cranelift::native::builder().map_err(UnsupportedTargetISA)?;
            let flags = build_isa_flags(cfg!(target_arch = "x86_64"), false)?;
            let target_isa = isa_builder.finish(flags)?;
            if !matches!(target_isa.name(), "x64" | "aarch64" | "riscv64") {
                return Err(UnsupportedTargetISA(
                    "fast JIT compilation is only supported on x64, aarch64, and riscv64",
                ));
            }
            Arc::clone(HOST_TARGET_ISA.get_or_init(|| target_isa))
        };
        let tier1_isa = if let Some(isa) = HOST_TIER1_ISA.get() {
            Arc::clone(isa)
        } else {
            let isa_builder = cranelift::native::builder().map_err(UnsupportedTargetISA)?;
            let flags = build_isa_flags(cfg!(target_arch = "x86_64"), true)?;
            let tier1_isa = isa_builder.finish(flags)?;
            Arc::clone(HOST_TIER1_ISA.get_or_init(|| tier1_isa))
        };
        Ok(Self {
            target_isa,
            tier1_isa,
            arena_slot: Arc::new(Mutex::new(None)),
            stats: Arc::new(ArenaStats::default()),
            ic_tables: Arc::new(Mutex::new(Vec::new())),
        })
    }

    /// Creates a new `PowerPC64` big-endian (Power ISA 2.02 + VMX/`AltiVec`) [`FastCompiler`].
    ///
    /// Automatically selects `ELFv1` (OPD) on `powerpc64-unknown-linux-gnu` and `ELFv2` (direct entry)
    /// on `powerpc64-unknown-linux-musl`, and detects VMX/`AltiVec` hardware support via `AT_HWCAP`.
    ///
    /// # Errors
    /// Returns an error if Cranelift flag setup fails.
    #[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
    pub fn new() -> Result<Self> {
        let abi = Ppc64Abi::host();
        let enable_vmx = Ppc64BeTarget::host_supports_vmx();
        let tier1_target = Ppc64BeTarget::new(false, abi, enable_vmx)?;
        let tier2_target = Ppc64BeTarget::new(true, abi, enable_vmx)?;
        Ok(Self {
            tier1_target,
            tier2_target,
            arena_slot: Arc::new(Mutex::new(None)),
            stats: Arc::new(ArenaStats::default()),
            ic_tables: Arc::new(Mutex::new(Vec::new())),
        })
    }

    /// Creates a new MIPS32 little-endian O32 (`PlayStation` 2 R5900 compatible, pure soft-float)
    /// [`FastCompiler`].
    ///
    /// # Errors
    /// Returns an error if Cranelift flag setup fails.
    #[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
    pub fn new() -> Result<Self> {
        let tier1_target = Mips32Target::new(false)?;
        let tier2_target = Mips32Target::new(true)?;
        Ok(Self {
            tier1_target,
            tier2_target,
            arena_slot: Arc::new(Mutex::new(None)),
            stats: Arc::new(ArenaStats::default()),
            ic_tables: Arc::new(Mutex::new(Vec::new())),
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
            ic_tables: Arc::new(Mutex::new(Vec::new())),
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

    #[cfg(not(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux")
    )))]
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

    #[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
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
            return Ok(Arc::new(SharedJitArena::new_ppc64(
                &self.tier2_target,
                helper_symbols,
                Arc::clone(&self.stats),
            )?));
        }
        let arena = Arc::new(SharedJitArena::new_ppc64(
            &self.tier2_target,
            helper_symbols,
            Arc::clone(&self.stats),
        )?);
        *slot = Some(Arc::clone(&arena));
        Ok(arena)
    }

    #[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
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
            return Ok(Arc::new(SharedJitArena::new_mips(
                &self.tier2_target,
                helper_symbols,
                Arc::clone(&self.stats),
            )?));
        }
        let arena = Arc::new(SharedJitArena::new_mips(
            &self.tier2_target,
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
    #[cfg(not(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux")
    )))]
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
        let code_insns = method
            .attributes
            .iter()
            .find_map(|attr| {
                if let Attribute::Code { code, .. } = attr {
                    Some(code.len())
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let isa: &dyn TargetIsa =
            if inliner.is_tier2() || inliner.use_wide_inline_budget() || code_insns <= 48 {
                self.target_isa.as_ref()
            } else {
                self.tier1_isa.as_ref()
            };
        let compiled = compile_to_ir_and_code(
            isa,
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
        } else if inliner.is_tier2() {
            2
        } else {
            1
        };
        self.track_ic_table(&compiled.ic_table);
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

    /// Compiles `method` into a live `PowerPC64` big-endian [`FastFunction`] (strict Power ISA
    /// 2.02 + VMX/`AltiVec`, `ELFv1` OPD or `ELFv2` direct entry).
    ///
    /// # Errors
    /// Returns an error if the bytecode is unsupported, PPC64 lowering fails, or arena publishing fails.
    #[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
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
        let code_insns = method
            .attributes
            .iter()
            .find_map(|attr| {
                if let Attribute::Code { code, .. } = attr {
                    Some(code.len())
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let ppc_target =
            if inliner.is_tier2() || inliner.use_wide_inline_budget() || code_insns <= 48 {
                &self.tier2_target
            } else {
                &self.tier1_target
            };
        let mut built = build_fast_ir(
            CompileTarget::Ppc64Be(ppc_target),
            arena.helper_decls(),
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            None,
            None,
            BundleEntryFacts::default(),
        )?;
        let compiled = compile_clif_to_ppc64(&mut built.module_ctx, ppc_target)?;
        let code = arena.publish_ppc64_function(&compiled)?;

        let tier = if inliner.is_mega_specialized() {
            if inliner.mega_profile_threshold().is_none() {
                4
            } else {
                3
            }
        } else if inliner.is_tier2() {
            2
        } else {
            1
        };
        self.track_ic_table(&built.ic_table);
        Ok(FastFunction::new(
            code,
            compiled.code.len(),
            built.arg_kinds,
            built.return_kind,
            built.ic_table,
            arena,
        )
        .with_tier(tier))
    }

    /// Compiles `method` into standalone `PowerPC64` big-endian machine code without requiring a
    /// live `PowerPC64` host.
    ///
    /// Available on all targets so `x86_64` tests and the Cell PPE static cycle/stall analyzer can
    /// compile real JVM bytecode methods, verify strict Power ISA 2.02 + VMX compliance, and model
    /// Cell Broadband Engine PPE performance offline.
    ///
    /// # Errors
    /// Returns an error if the bytecode is unsupported or PPC64 lowering fails.
    pub fn compile_ppc64_code_with_inliner(
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        heap: FlatHeapAbi,
        inliner: &dyn InlineProvider,
        abi: Ppc64Abi,
        enable_vmx: bool,
    ) -> Result<(
        CompiledPpc64Code,
        Vec<FastValueKind>,
        FastValueKind,
        Arc<FastIcTable>,
    )> {
        let ppc_target = Ppc64BeTarget::new(
            inliner.is_tier2() || inliner.use_wide_inline_budget(),
            abi,
            enable_vmx,
        )?;
        let helper_decls = HelperDecls::for_target(CompileTarget::Ppc64Be(&ppc_target))?;
        let mut built = build_fast_ir(
            CompileTarget::Ppc64Be(&ppc_target),
            &helper_decls,
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            None,
            None,
            BundleEntryFacts::default(),
        )?;
        let compiled = compile_clif_to_ppc64(&mut built.module_ctx, &ppc_target)?;
        Ok((compiled, built.arg_kinds, built.return_kind, built.ic_table))
    }

    /// Compiles `method` into a live MIPS32 O32 LE (`PlayStation` 2 R5900 compatible, pure
    /// soft-float) [`FastFunction`].
    ///
    /// # Errors
    /// Returns an error if the bytecode is unsupported, MIPS lowering fails, or arena publishing fails.
    #[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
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
        let code_insns = method
            .attributes
            .iter()
            .find_map(|attr| {
                if let Attribute::Code { code, .. } = attr {
                    Some(code.len())
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let mips_target =
            if inliner.is_tier2() || inliner.use_wide_inline_budget() || code_insns <= 48 {
                &self.tier2_target
            } else {
                &self.tier1_target
            };
        let mut built = build_fast_ir(
            CompileTarget::Mips32Le(mips_target),
            arena.helper_decls(),
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            None,
            None,
            BundleEntryFacts::default(),
        )?;
        let compiled = compile_clif_to_mips(&mut built.module_ctx, mips_target)?;
        let code = arena.publish_mips_function(&compiled)?;

        let tier = if inliner.is_mega_specialized() {
            if inliner.mega_profile_threshold().is_none() {
                4
            } else {
                3
            }
        } else if inliner.is_tier2() {
            2
        } else {
            1
        };
        self.track_ic_table(&built.ic_table);
        Ok(FastFunction::new(
            code,
            compiled.code.len(),
            built.arg_kinds,
            built.return_kind,
            built.ic_table,
            arena,
        )
        .with_tier(tier))
    }

    /// Compiles `method` into standalone MIPS32 O32 LE (`PlayStation` 2 R5900 compatible) machine
    /// code without requiring a live MIPS host.
    ///
    /// Available on all targets so `x86_64` tests and the PS2 Emotion Engine R5900 static
    /// cycle/hazard analyzer (`mips_jpc_model`) can compile real JVM bytecode methods, verify
    /// strict R5900 ISA compliance, and model PS2/PCSX2 DOOM performance offline.
    ///
    /// # Errors
    /// Returns an error if the bytecode is unsupported or MIPS lowering fails.
    pub fn compile_mips_code_with_inliner(
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        heap: FlatHeapAbi,
        inliner: &dyn InlineProvider,
    ) -> Result<(
        CompiledMipsCode,
        Vec<FastValueKind>,
        FastValueKind,
        Arc<FastIcTable>,
    )> {
        let mips_target =
            Mips32Target::new(inliner.is_tier2() || inliner.use_wide_inline_budget())?;
        let helper_decls = HelperDecls::for_target(CompileTarget::Mips32Le(&mips_target))?;
        let mut built = build_fast_ir(
            CompileTarget::Mips32Le(&mips_target),
            &helper_decls,
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            None,
            None,
            BundleEntryFacts::default(),
        )?;
        let compiled = compile_clif_to_mips(&mut built.module_ctx, &mips_target)?;
        Ok((compiled, built.arg_kinds, built.return_kind, built.ic_table))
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
        self.track_ic_table(&ic_table);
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
    #[cfg(not(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux")
    )))]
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

        self.track_ic_table(&compiled.ic_table);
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
    /// bytecode offset `osr_bci` into a live `PowerPC64` big-endian [`FastFunction`].
    ///
    /// # Errors
    /// Returns an error if `osr_bci` is invalid, PPC64 lowering fails, or arena publishing fails.
    #[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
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
        let mut built = build_fast_ir(
            CompileTarget::Ppc64Be(&self.tier2_target),
            arena.helper_decls(),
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
        let compiled = compile_clif_to_ppc64(&mut built.module_ctx, &self.tier2_target)?;
        let code = arena.publish_ppc64_function(&compiled)?;

        self.track_ic_table(&built.ic_table);
        Ok(FastFunction::new(
            code,
            compiled.code.len(),
            built.arg_kinds,
            built.return_kind,
            built.ic_table,
            arena,
        ))
    }

    /// Compiles an On-Stack Replacement (OSR) loop-header entry point for `method` starting at
    /// bytecode offset `osr_bci` into a live MIPS32 O32 LE [`FastFunction`].
    ///
    /// # Errors
    /// Returns an error if `osr_bci` is invalid, MIPS lowering fails, or arena publishing fails.
    #[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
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
        let mut built = build_fast_ir(
            CompileTarget::Mips32Le(&self.tier2_target),
            arena.helper_decls(),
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
        let compiled = compile_clif_to_mips(&mut built.module_ctx, &self.tier2_target)?;
        let code = arena.publish_mips_function(&compiled)?;

        self.track_ic_table(&built.ic_table);
        Ok(FastFunction::new(
            code,
            compiled.code.len(),
            built.arg_kinds,
            built.return_kind,
            built.ic_table,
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
        self.track_ic_table(&built.ic_table);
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
        #[cfg(not(any(
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux")
        )))]
        let (code, code_bytes) = {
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
                let compiled =
                    module_ctx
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
            let compiled_code = module_ctx.compiled_code().ok_or_else(|| {
                InternalError("missing compiled trampoline code buffer".to_owned())
            })?;
            let code = arena.publish_compiled_function(
                &signature,
                &module_ctx.func,
                alignment,
                compiled_code.code_buffer(),
                compiled_code.buffer.relocs(),
            )?;
            (code, code_bytes)
        };
        #[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
        let (code, code_bytes) = {
            let (_signature, mut module_ctx) = build_sync_intrinsic_trampoline_ir(
                CompileTarget::Ppc64Be(&self.tier2_target),
                arena.helper_decls(),
                arg_kinds.len(),
                desc_ptr,
                identity_hash_fast_path,
            )?;
            let compiled = compile_clif_to_ppc64(&mut module_ctx, &self.tier2_target)?;
            let code = arena.publish_ppc64_function(&compiled)?;
            (code, compiled.code.len())
        };
        #[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
        let (code, code_bytes) = {
            let (_signature, mut module_ctx) = build_sync_intrinsic_trampoline_ir(
                CompileTarget::Mips32Le(&self.tier2_target),
                arena.helper_decls(),
                arg_kinds.len(),
                desc_ptr,
                identity_hash_fast_path,
            )?;
            let compiled = compile_clif_to_mips(&mut module_ctx, &self.tier2_target)?;
            let code = arena.publish_mips_function(&compiled)?;
            (code, compiled.code.len())
        };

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
        self.track_ic_table(&ic_table);
        Ok(FastFunction::new(
            code,
            code_bytes,
            arg_kinds,
            return_kind,
            ic_table,
            arena,
        ))
    }

    /// Compiles a direct native C-ABI JNI stub for a primitive-only static JNI method
    /// (`JNIEnv*`, `jclass`, primitive parameters -> void or primitive return).
    ///
    /// On the common uncontended fast path (cached per-thread `JNIEnv*`, no pending TLAB bumps, no
    /// held thin locks, no active safepoint, top-level native depth `0`), detaches/re-attaches
    /// `MutatorSlot::state` inline via `atomic_cas`, invokes `native_fn_ptr` directly with the
    /// platform C calling convention, and returns with zero FFI helper calls and zero mutex locks.
    /// Falls back cleanly to `jni_enter_ptr` / `jni_exit_ptr` / `jni_inline_exit_slow_ptr` for
    /// first-call pinning, TLAB flushes, thin locks, GC scans, local refs, or pending exceptions.
    ///
    /// # Errors
    /// Returns an error if Cranelift IR verification, compilation, or arena publishing fails.
    #[cfg(not(target_family = "wasm"))]
    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        clippy::cast_possible_wrap,
        reason = "emits inline lock-free fast path + cold slow path for direct C-ABI JNI stubs"
    )]
    pub fn compile_jni_direct_trampoline(
        &self,
        param_kinds: &[JniPrimitiveKind],
        return_kind: Option<JniPrimitiveKind>,
        native_fn_ptr: usize,
        jclass_handle: usize,
        class_ptr: usize,
        method_ptr: usize,
        meta_ptr: usize,
        env_layout: JniDirectEnvLayout,
        jni_enter_ptr: usize,
        jni_exit_ptr: usize,
        jni_inline_exit_slow_ptr: usize,
        owner: Arc<dyn Any + Send + Sync>,
        helper_symbols: &[(&str, *const u8)],
    ) -> Result<FastFunction> {
        #[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
        {
            // The MIPS32 JIT backend passes all float/double values in integer GPRs (soft-float
            // O32). Decline direct native JNI calls with `jfloat`/`jdouble` parameters or return
            // values so hard-float `mipsel-unknown-linux-gnu` C libraries safely fall back to the
            // standard JNI bridge instead of mismatching `$f12`/`$f14`/`$f0` vs `$a0..$a3`/`$v0`.
            let has_fp = matches!(
                return_kind,
                Some(JniPrimitiveKind::Float | JniPrimitiveKind::Double)
            ) || param_kinds
                .iter()
                .any(|k| matches!(k, JniPrimitiveKind::Float | JniPrimitiveKind::Double));
            if has_fp {
                return Err(InternalError(
                    "mips32 direct JNI trampoline declines float/double C-ABI signatures".into(),
                ));
            }
        }
        let arena = self.get_or_init_arena(helper_symbols)?;
        #[cfg(not(any(
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux")
        )))]
        let target = CompileTarget::Native(self.target_isa.as_ref());
        #[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
        let target = CompileTarget::Ppc64Be(&self.tier2_target);
        #[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
        let target = CompileTarget::Mips32Le(&self.tier2_target);
        let ptr_type = target.pointer_type();
        let call_conv = target.default_call_conv();
        let arity = param_kinds.len();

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

            // Build native C-ABI signature `(JNIEnv*, jclass, primitive_args...) -> ret`.
            let jni_abi_param = |kind: JniPrimitiveKind| match kind {
                JniPrimitiveKind::Boolean => AbiParam {
                    value_type: types::I8,
                    purpose: ArgumentPurpose::Normal,
                    extension: ArgumentExtension::Uext,
                },
                JniPrimitiveKind::Byte => AbiParam {
                    value_type: types::I8,
                    purpose: ArgumentPurpose::Normal,
                    extension: ArgumentExtension::Sext,
                },
                JniPrimitiveKind::Char => AbiParam {
                    value_type: types::I16,
                    purpose: ArgumentPurpose::Normal,
                    extension: ArgumentExtension::Uext,
                },
                JniPrimitiveKind::Short => AbiParam {
                    value_type: types::I16,
                    purpose: ArgumentPurpose::Normal,
                    extension: ArgumentExtension::Sext,
                },
                JniPrimitiveKind::Int => AbiParam {
                    value_type: types::I32,
                    purpose: ArgumentPurpose::Normal,
                    extension: ArgumentExtension::Sext,
                },
                JniPrimitiveKind::Long => AbiParam::new(types::I64),
                JniPrimitiveKind::Float => AbiParam::new(types::F32),
                JniPrimitiveKind::Double => AbiParam::new(types::F64),
            };

            let mut c_sig = Signature::new(call_conv);
            c_sig.params.push(AbiParam::new(ptr_type));
            c_sig.params.push(AbiParam::new(ptr_type));
            for &pk in param_kinds {
                c_sig.params.push(jni_abi_param(pk));
            }
            if let Some(rk) = return_kind {
                c_sig.returns.push(jni_abi_param(rk));
            }
            let c_sig_ref = builder.import_signature(c_sig);

            let build_c_args =
                |builder: &mut FunctionBuilder<'_>, params: &[Value], jni_env: Value| {
                    let jclass_val = builder.ins().iconst(ptr_type, jclass_handle as i64);
                    let mut c_args = Vec::with_capacity(2 + arity);
                    c_args.push(jni_env);
                    c_args.push(jclass_val);
                    for (idx, &pk) in param_kinds.iter().enumerate() {
                        let raw = if arity <= MAX_REG_ARGS {
                            params[idx + 1]
                        } else {
                            builder.ins().load(
                                types::I64,
                                MemFlagsData::trusted(),
                                params[1],
                                (idx * 8) as i32,
                            )
                        };
                        let c_val = match pk {
                            JniPrimitiveKind::Boolean => {
                                let i32_v = builder.ins().ireduce(types::I32, raw);
                                builder.ins().icmp_imm_s(IntCC::NotEqual, i32_v, 0)
                            }
                            JniPrimitiveKind::Byte => builder.ins().ireduce(types::I8, raw),
                            JniPrimitiveKind::Char | JniPrimitiveKind::Short => {
                                builder.ins().ireduce(types::I16, raw)
                            }
                            JniPrimitiveKind::Int => builder.ins().ireduce(types::I32, raw),
                            JniPrimitiveKind::Long => raw,
                            JniPrimitiveKind::Float => {
                                let bits = builder.ins().ireduce(types::I32, raw);
                                builder.ins().bitcast(types::F32, MemFlagsData::new(), bits)
                            }
                            JniPrimitiveKind::Double => {
                                builder.ins().bitcast(types::F64, MemFlagsData::new(), raw)
                            }
                        };
                        c_args.push(c_val);
                    }
                    c_args
                };

            let encode_c_ret = |builder: &mut FunctionBuilder<'_>, c_ret: Option<Value>| match (
                return_kind,
                c_ret,
            ) {
                (Some(JniPrimitiveKind::Boolean), Some(v)) => {
                    let nz = builder.ins().icmp_imm_s(IntCC::NotEqual, v, 0);
                    builder.ins().uextend(types::I64, nz)
                }
                (
                    Some(JniPrimitiveKind::Byte | JniPrimitiveKind::Short | JniPrimitiveKind::Int),
                    Some(v),
                ) => builder.ins().sextend(types::I64, v),
                (Some(JniPrimitiveKind::Char), Some(v)) => builder.ins().uextend(types::I64, v),
                (Some(JniPrimitiveKind::Long), Some(v)) => v,
                (Some(JniPrimitiveKind::Float), Some(v)) => {
                    let bits = builder.ins().bitcast(types::I32, MemFlagsData::new(), v);
                    builder.ins().uextend(types::I64, bits)
                }
                (Some(JniPrimitiveKind::Double), Some(v)) => {
                    builder.ins().bitcast(types::I64, MemFlagsData::new(), v)
                }
                (None, _) | (Some(_), None) => builder.ins().iconst(types::I64, 0),
            };

            let entry = builder.create_block();
            let chk_tlab = builder.create_block();
            let chk_state_ptr = builder.create_block();
            let chk_sp = builder.create_block();
            let chk_depth = builder.create_block();
            let chk_state = builder.create_block();
            let fast_detach = builder.create_block();
            let fast_rollback = builder.create_block();
            let fast_call = builder.create_block();
            let fast_post_reatt = builder.create_block();
            let fast_exit_ok = builder.create_block();
            let fast_exit_slow = builder.create_block();
            builder.append_block_param(fast_exit_slow, types::I32);
            let slow_enter = builder.create_block();

            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.seal_block(entry);

            let abi = target.abi_layout();
            let params: Vec<Value> = builder.block_params(entry).to_vec();
            let ctx_ptr = params[0];

            // Guard 1: `thin_lock_obj == 0` AND `cached_jni_env != 0`.
            let thin_lock_obj = builder.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                ctx_ptr,
                abi.ctx_thin_lock_obj,
            );
            let env_ptr = builder.ins().load(
                ptr_type,
                MemFlagsData::trusted(),
                ctx_ptr,
                abi.ctx_cached_jni_env,
            );
            let no_thin = builder.ins().icmp_imm_s(IntCC::Equal, thin_lock_obj, 0);
            let has_env = builder.ins().icmp_imm_s(IntCC::NotEqual, env_ptr, 0);
            let g1 = builder.ins().band(no_thin, has_env);
            builder.ins().brif(g1, chk_tlab, &[], slow_enter, &[]);

            // Guard 2: `tlab_cursor == tlab_span_start` AND `local_alloc_objects == 0`.
            builder.switch_to_block(chk_tlab);
            builder.seal_block(chk_tlab);
            let tlab_cursor = builder.ins().load(
                ptr_type,
                MemFlagsData::trusted(),
                ctx_ptr,
                abi.ctx_tlab_cursor,
            );
            let tlab_span_start = builder.ins().load(
                ptr_type,
                MemFlagsData::trusted(),
                ctx_ptr,
                abi.ctx_tlab_span_start,
            );
            let alloc_objs = builder.ins().load(
                ptr_type,
                MemFlagsData::trusted(),
                ctx_ptr,
                abi.ctx_local_alloc_objects,
            );
            let cursor_clean = builder
                .ins()
                .icmp(IntCC::Equal, tlab_cursor, tlab_span_start);
            let objs_clean = builder.ins().icmp_imm_s(IntCC::Equal, alloc_objs, 0);
            let g2 = builder.ins().band(cursor_clean, objs_clean);
            builder.ins().brif(g2, chk_state_ptr, &[], slow_enter, &[]);

            // Guard 3: `gc_slot_state != 0` AND `safepoint_flag != 0`.
            builder.switch_to_block(chk_state_ptr);
            builder.seal_block(chk_state_ptr);
            let state_ptr = builder.ins().load(
                ptr_type,
                MemFlagsData::trusted(),
                ctx_ptr,
                abi.ctx_gc_slot_state,
            );
            let sp_flag_ptr = builder.ins().load(
                ptr_type,
                MemFlagsData::trusted(),
                ctx_ptr,
                abi.ctx_safepoint_flag,
            );
            let has_state = builder.ins().icmp_imm_s(IntCC::NotEqual, state_ptr, 0);
            let has_sp = builder.ins().icmp_imm_s(IntCC::NotEqual, sp_flag_ptr, 0);
            let g3 = builder.ins().band(has_state, has_sp);
            builder.ins().brif(g3, chk_sp, &[], slow_enter, &[]);

            // Guard 4: `*safepoint_flag == 0`.
            builder.switch_to_block(chk_sp);
            builder.seal_block(chk_sp);
            let sp_val = builder
                .ins()
                .load(types::I8, MemFlagsData::trusted(), sp_flag_ptr, 0);
            let sp_clear = builder.ins().icmp_imm_s(IntCC::Equal, sp_val, 0);
            builder
                .ins()
                .brif(sp_clear, chk_depth, &[], slow_enter, &[]);

            // Guard 5: `env.native_call_depth == 0`.
            builder.switch_to_block(chk_depth);
            builder.seal_block(chk_depth);
            let depth = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                env_ptr,
                env_layout.native_call_depth_offset,
            );
            let depth_zero = builder.ins().icmp_imm_s(IntCC::Equal, depth, 0);
            builder
                .ins()
                .brif(depth_zero, chk_state, &[], slow_enter, &[]);

            // Guard 6: `*gc_slot_state` in `1..=(u32::MAX - 1)` (attached, not detached/scanning).
            builder.switch_to_block(chk_state);
            builder.seal_block(chk_state);
            let cur_state = builder
                .ins()
                .load(types::I32, MemFlagsData::trusted(), state_ptr, 0);
            let one32 = builder.ins().iconst(types::I32, 1);
            let max_minus_one = builder.ins().iconst(types::I32, i64::from(u32::MAX - 1));
            let cur_minus_one = builder.ins().isub(cur_state, one32);
            let state_ok =
                builder
                    .ins()
                    .icmp(IntCC::UnsignedLessThan, cur_minus_one, max_minus_one);
            builder
                .ins()
                .brif(state_ok, fast_detach, &[], slow_enter, &[]);

            // Fast inline detach: publish active native metadata + `shadow_frame_top`, snapshot
            // `tlab_epoch`, and CAS `gc_slot_state: cur_state -> 0` (full barrier).
            builder.switch_to_block(fast_detach);
            builder.seal_block(fast_detach);
            let cls_val = builder.ins().iconst(ptr_type, class_ptr as i64);
            let meth_val = builder.ins().iconst(ptr_type, method_ptr as i64);
            builder.ins().store(
                MemFlagsData::trusted(),
                cls_val,
                env_ptr,
                env_layout.active_native_class_offset,
            );
            builder.ins().store(
                MemFlagsData::trusted(),
                meth_val,
                env_ptr,
                env_layout.active_native_method_offset,
            );
            builder.ins().store(
                MemFlagsData::trusted(),
                one32,
                env_ptr,
                env_layout.native_call_depth_offset,
            );
            let sf_top = builder.ins().load(
                ptr_type,
                MemFlagsData::trusted(),
                ctx_ptr,
                abi.ctx_shadow_frame_top,
            );
            let slot_sf_ptr = builder.ins().load(
                ptr_type,
                MemFlagsData::trusted(),
                ctx_ptr,
                abi.ctx_gc_slot_shadow_frame_top,
            );
            builder
                .ins()
                .store(MemFlagsData::trusted(), sf_top, slot_sf_ptr, 0);
            let epoch_ptr = builder.ins().load(
                ptr_type,
                MemFlagsData::trusted(),
                ctx_ptr,
                abi.ctx_gc_slot_tlab_epoch,
            );
            let ep_before = if abi.is_32bit() && !abi.is_wasm32 {
                builder
                    .ins()
                    .atomic_load(types::I64, MemFlagsData::trusted(), epoch_ptr)
            } else {
                builder
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), epoch_ptr, 0)
            };
            let zero32 = builder.ins().iconst(types::I32, 0);
            let prev_state =
                builder
                    .ins()
                    .atomic_cas(MemFlagsData::trusted(), state_ptr, cur_state, zero32);
            let detached_ok = builder.ins().icmp(IntCC::Equal, prev_state, cur_state);
            builder
                .ins()
                .brif(detached_ok, fast_call, &[], fast_rollback, &[]);

            // Rollback if detach CAS raced unexpectedly (cannot normally happen on owning thread).
            builder.switch_to_block(fast_rollback);
            builder.seal_block(fast_rollback);
            let zero_ptr_rb = builder.ins().iconst(ptr_type, 0);
            builder.ins().store(
                MemFlagsData::trusted(),
                zero_ptr_rb,
                env_ptr,
                env_layout.active_native_class_offset,
            );
            builder.ins().store(
                MemFlagsData::trusted(),
                zero_ptr_rb,
                env_ptr,
                env_layout.active_native_method_offset,
            );
            builder.ins().store(
                MemFlagsData::trusted(),
                zero32,
                env_ptr,
                env_layout.native_call_depth_offset,
            );
            builder.ins().jump(slow_enter, &[]);

            // Direct native C-ABI call on the lock-free fast path!
            builder.switch_to_block(fast_call);
            builder.seal_block(fast_call);
            let c_args_fast = build_c_args(&mut builder, &params, env_ptr);
            let fn_val_fast = builder.ins().iconst(ptr_type, native_fn_ptr as i64);
            let c_call_fast = builder
                .ins()
                .call_indirect(c_sig_ref, fn_val_fast, &c_args_fast);
            let c_ret_fast = return_kind.map(|_| builder.inst_results(c_call_fast)[0]);

            // Re-attach inline via CAS `0 -> cur_state` (full barrier).
            let reatt =
                builder
                    .ins()
                    .atomic_cas(MemFlagsData::trusted(), state_ptr, zero32, cur_state);
            let reatt_ok = builder.ins().icmp_imm_s(IntCC::Equal, reatt, 0);
            builder.ins().brif(
                reatt_ok,
                fast_post_reatt,
                &[],
                fast_exit_slow,
                &[BlockArg::Value(zero32)],
            );

            // Check that no GC scan/upcall touched `tlab_epoch` and neither exception nor local
            // refs were created during the native call.
            builder.switch_to_block(fast_post_reatt);
            builder.seal_block(fast_post_reatt);
            let ep_after = if abi.is_32bit() && !abi.is_wasm32 {
                builder
                    .ins()
                    .atomic_load(types::I64, MemFlagsData::trusted(), epoch_ptr)
            } else {
                builder
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), epoch_ptr, 0)
            };
            let has_exc = builder.ins().load(
                types::I8,
                MemFlagsData::trusted(),
                env_ptr,
                env_layout.has_pending_exception_offset,
            );
            let has_loc = builder.ins().load(
                types::I8,
                MemFlagsData::trusted(),
                env_ptr,
                env_layout.has_local_refs_offset,
            );
            let dirty_flags = builder.ins().bor(has_exc, has_loc);
            let ep_changed = builder.ins().icmp(IntCC::NotEqual, ep_after, ep_before);
            let flags_nz = builder.ins().icmp_imm_s(IntCC::NotEqual, dirty_flags, 0);
            let need_slow_exit = builder.ins().bor(ep_changed, flags_nz);
            builder.ins().brif(
                need_slow_exit,
                fast_exit_slow,
                &[BlockArg::Value(one32)],
                fast_exit_ok,
                &[],
            );

            // Clean fast exit: clear active native metadata and `native_call_depth`, return!
            builder.switch_to_block(fast_exit_ok);
            builder.seal_block(fast_exit_ok);
            let zero_ptr = builder.ins().iconst(ptr_type, 0);
            builder.ins().store(
                MemFlagsData::trusted(),
                zero_ptr,
                env_ptr,
                env_layout.active_native_class_offset,
            );
            builder.ins().store(
                MemFlagsData::trusted(),
                zero_ptr,
                env_ptr,
                env_layout.active_native_method_offset,
            );
            builder.ins().store(
                MemFlagsData::trusted(),
                zero32,
                env_ptr,
                env_layout.native_call_depth_offset,
            );
            let encoded_fast = encode_c_ret(&mut builder, c_ret_fast);
            builder.ins().return_(&[encoded_fast]);

            // Cold inline exit slow path: finishes re-attach if collector was scanning, clears
            // local refs / pending exceptions, and reloads TLAB if `tlab_epoch` changed.
            builder.switch_to_block(fast_exit_slow);
            builder.seal_block(fast_exit_slow);
            let already_reattached = builder.block_params(fast_exit_slow)[0];
            let mut inline_exit_sig = Signature::new(call_conv);
            inline_exit_sig.params.push(AbiParam::new(ptr_type));
            inline_exit_sig.params.push(AbiParam::new(ptr_type));
            inline_exit_sig.params.push(AbiParam {
                value_type: types::I32,
                purpose: ArgumentPurpose::Normal,
                extension: ArgumentExtension::Uext,
            });
            inline_exit_sig.params.push(AbiParam::new(types::I64));
            inline_exit_sig.params.push(AbiParam {
                value_type: types::I32,
                purpose: ArgumentPurpose::Normal,
                extension: ArgumentExtension::Uext,
            });
            let inline_exit_sig_ref = builder.import_signature(inline_exit_sig);
            let inline_exit_fn = builder
                .ins()
                .iconst(ptr_type, jni_inline_exit_slow_ptr as i64);
            builder.ins().call_indirect(
                inline_exit_sig_ref,
                inline_exit_fn,
                &[ctx_ptr, env_ptr, cur_state, ep_before, already_reattached],
            );
            let encoded_fast_slow = encode_c_ret(&mut builder, c_ret_fast);
            builder.ins().return_(&[encoded_fast_slow]);

            // Cold slow enter/exit path: pins `FastJniPin` on first call, flushes TLAB / inflates
            // thin locks / handles nested or foreign `JNIEnv` scopes.
            builder.switch_to_block(slow_enter);
            builder.seal_block(slow_enter);
            let state_slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                JNI_DIRECT_STATE_SIZE,
                3,
            ));
            let jni_state_ptr = builder.ins().stack_addr(ptr_type, state_slot, 0);

            let mut enter_sig = Signature::new(call_conv);
            enter_sig.params.push(AbiParam::new(ptr_type));
            enter_sig.params.push(AbiParam::new(ptr_type));
            enter_sig.params.push(AbiParam::new(ptr_type));
            enter_sig.returns.push(AbiParam::new(ptr_type));
            let enter_sig_ref = builder.import_signature(enter_sig);
            let enter_fn = builder.ins().iconst(ptr_type, jni_enter_ptr as i64);
            let stub_meta_val = builder.ins().iconst(ptr_type, meta_ptr as i64);
            let enter_call = builder.ins().call_indirect(
                enter_sig_ref,
                enter_fn,
                &[ctx_ptr, jni_state_ptr, stub_meta_val],
            );
            let jni_env_slow = builder.inst_results(enter_call)[0];

            let c_args_slow = build_c_args(&mut builder, &params, jni_env_slow);
            let fn_val_slow = builder.ins().iconst(ptr_type, native_fn_ptr as i64);
            let c_call_slow = builder
                .ins()
                .call_indirect(c_sig_ref, fn_val_slow, &c_args_slow);
            let c_ret_slow = return_kind.map(|_| builder.inst_results(c_call_slow)[0]);

            let mut exit_sig = Signature::new(call_conv);
            exit_sig.params.push(AbiParam::new(ptr_type));
            exit_sig.params.push(AbiParam::new(ptr_type));
            let exit_sig_ref = builder.import_signature(exit_sig);
            let exit_fn = builder.ins().iconst(ptr_type, jni_exit_ptr as i64);
            builder
                .ins()
                .call_indirect(exit_sig_ref, exit_fn, &[ctx_ptr, jni_state_ptr]);

            let encoded_slow = encode_c_ret(&mut builder, c_ret_slow);
            builder.ins().return_(&[encoded_slow]);
            builder.finalize(target.frontend_config());
        }

        if cfg!(debug_assertions)
            && let Err(errors) = codegen::verify_function(&module_ctx.func, target.flags_or_isa())
        {
            return Err(InternalError(format!(
                "fast JIT direct JNI trampoline IR verification failed: {errors}"
            )));
        }

        #[cfg(not(any(
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux")
        )))]
        let (code, code_bytes) = {
            let target_isa = self.target_isa.as_ref();
            let mut ctrl_plane = codegen::control::ControlPlane::default();
            let (alignment, code_bytes) = {
                let compiled =
                    module_ctx
                        .compile(target_isa, &mut ctrl_plane)
                        .map_err(|error| {
                            InternalError(format!(
                                "fast JIT direct JNI trampoline compilation failed: {error:?}"
                            ))
                        })?;
                (
                    u64::from(compiled.buffer.min_alignment),
                    compiled.code_buffer().len(),
                )
            };
            let compiled_code = module_ctx.compiled_code().ok_or_else(|| {
                InternalError("missing compiled direct JNI stub buffer".to_owned())
            })?;
            let code = arena.publish_compiled_function(
                &signature,
                &module_ctx.func,
                alignment,
                compiled_code.code_buffer(),
                compiled_code.buffer.relocs(),
            )?;
            (code, code_bytes)
        };
        #[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
        let (code, code_bytes) = {
            let _ = &signature;
            let compiled = compile_clif_to_ppc64(&mut module_ctx, &self.tier2_target)?;
            let code = arena.publish_ppc64_function(&compiled)?;
            (code, compiled.code.len())
        };
        #[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
        let (code, code_bytes) = {
            let _ = &signature;
            let compiled = compile_clif_to_mips(&mut module_ctx, &self.tier2_target)?;
            let code = arena.publish_mips_function(&compiled)?;
            (code, compiled.code.len())
        };

        let arg_kinds: Vec<FastValueKind> =
            param_kinds.iter().map(|k| k.fast_value_kind()).collect();
        let fast_ret_kind =
            return_kind.map_or(FastValueKind::Void, JniPrimitiveKind::fast_value_kind);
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
            fast_ret_kind,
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
        self.track_ic_table(&ic_table);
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
            let abi = target.abi_layout();
            let mark_word = if abi.is_32bit() && !abi.is_wasm32 {
                // On 32-bit native targets (e.g., MIPS32/R5900), `ObjectHeader::mark_word` is a
                // `portable_atomic::AtomicU64`; a non-atomic `I64` load lowers to two 32-bit `lw`
                // instructions and can tear between `HASH_BIT` and upper `ObjectId` bits.
                builder
                    .ins()
                    .atomic_load(types::I64, MemFlagsData::trusted(), obj_ptr)
            } else {
                builder
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), obj_ptr, 0)
            };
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

#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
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
