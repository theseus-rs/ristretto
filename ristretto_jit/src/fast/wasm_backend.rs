//! Cranelift CLIF-to-WebAssembly backend for [`FastCompiler`](super::FastCompiler).
//!
//! Uses Cranelift's target-independent mid-end optimization pipeline (CFG/domtree, unreachable
//! code elimination, constant phi removal, alias resolution, and full `egraph` GVN/LICM/DCE/folding
//! at Tier-2) followed by structured control-flow lowering ([`mod@cfg`], [`lower`]) and WebAssembly 3.0
//! binary encoding ([`emit`]).

pub(crate) mod cfg;
mod clif_opt;
pub(crate) mod emit;
pub(crate) mod lower;
#[cfg(all(
    test,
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
mod tests;

use crate::Error::InternalError;
use crate::Result;
use crate::fast::abi::{FastIcTable, FastValueKind};
use crate::fast::arena::HelperDecls;
use ahash::AHashMap;
use clif_opt::{
    collapse_boolean_diamonds, forward_constant_jumps, prune_redundant_branches,
    thread_constant_branches,
};
use cranelift::codegen;
use cranelift::codegen::control::ControlPlane;
use cranelift::codegen::ir::immediates::Offset32;
use cranelift::codegen::ir::{InstructionData, MemFlags, Opcode, Type, types};
use cranelift::codegen::isa::{CallConv, TargetFrontendConfig};
use cranelift::codegen::settings::{self, Configurable, Flags, FlagsOrIsa};
use std::sync::Arc;
use target_lexicon::PointerWidth;

pub(crate) use lower::WasmEmitOptions;

/// Compiled standalone WebAssembly module and associated runtime metadata produced by the
/// CLIF-to-Wasm backend.
///
/// Returned by [`FastCompiler::compile_wasm_bytes_with_inliner`](super::FastCompiler::compile_wasm_bytes_with_inliner)
/// and its OSR/trampoline counterparts for both live `wasm32` instantiation and offline Wasmtime
/// verification tests.
#[derive(Clone, Debug)]
pub struct CompiledWasmModule {
    /// Standalone WebAssembly binary bytes exporting its entry function as `"f"`.
    pub wasm_bytes: Vec<u8>,
    /// JVM argument slot kinds matching the compiled fast-JIT ABI.
    pub arg_kinds: Vec<FastValueKind>,
    /// JVM return value kind.
    pub return_kind: FastValueKind,
    /// Per-function inline-cache and deoptimization metadata table.
    pub ic_table: Arc<FastIcTable>,
    /// Compilation tier (`1` = `OptLevel::None`, `2` = `OptLevel::Speed`).
    pub tier: u8,
}

/// Target configuration for Cranelift's target-independent mid-end and CLIF-to-Wasm lowering.
#[derive(Clone)]
pub(crate) struct Wasm32Target {
    flags: Flags,
    is_tier2: bool,
}

impl std::fmt::Debug for Wasm32Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Wasm32Target")
            .field("opt_level", &self.flags.opt_level())
            .field("is_tier2", &self.is_tier2)
            .finish_non_exhaustive()
    }
}

impl Wasm32Target {
    /// Builds a `Wasm32Target` configured with Cranelift's SSA `egraph` mid-end (`opt_level =
    /// speed`, enabled for all Tier-2 functions and bounded Tier-1 functions so megamorphic
    /// leaf callees get full GVN/folding/DCE on first compile without slowing huge cold `<clinit>`s).
    pub(crate) fn for_tier(is_tier2: bool) -> Result<Self> {
        let mut flag_builder = settings::builder();
        flag_builder
            .set("opt_level", "speed")
            .map_err(|e| InternalError(format!("failed to set wasm opt_level=speed: {e}")))?;
        flag_builder
            .set("enable_alias_analysis", "true")
            .map_err(|e| InternalError(format!("failed to set enable_alias_analysis: {e}")))?;
        flag_builder
            .set(
                "enable_verifier",
                if cfg!(debug_assertions) {
                    "true"
                } else {
                    "false"
                },
            )
            .map_err(|e| InternalError(format!("failed to set enable_verifier: {e}")))?;
        Ok(Self {
            flags: Flags::new(flag_builder),
            is_tier2,
        })
    }

    /// Returns the Cranelift [`Flags`] configured for this tier.
    #[inline]
    pub(crate) const fn flags(&self) -> &Flags {
        &self.flags
    }

    /// Returns the 32-bit little-endian [`TargetFrontendConfig`] for `wasm32`.
    #[inline]
    pub(crate) const fn frontend_config() -> TargetFrontendConfig {
        TargetFrontendConfig {
            default_call_conv: CallConv::SystemV,
            pointer_width: PointerWidth::U32,
            page_size_align_log2: 16,
        }
    }
}

/// Unified target handle passed through [`FastCompiler`](super::FastCompiler) IR construction so
/// native 64-bit ISAs, `PowerPC64` big-endian, `MIPS32` little-endian (PS2 R5900), and the
/// 32-bit Wasm backend share the exact same bytecode-to-CLIF frontend.
#[derive(Clone, Copy)]
pub(crate) enum CompileTarget<'a> {
    #[cfg(not(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux")
    )))]
    Native(&'a dyn codegen::isa::TargetIsa),
    Ppc64Be(&'a crate::fast::ppc64_backend::Ppc64BeTarget),
    Mips32Le(&'a crate::fast::mips_backend::Mips32Target),
    Wasm32(&'a Wasm32Target),
}

impl<'a> CompileTarget<'a> {
    #[inline]
    pub(crate) fn name(self) -> &'static str {
        match self {
            #[cfg(not(any(
                target_family = "wasm",
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
                all(target_arch = "mips", target_endian = "little", target_os = "linux")
            )))]
            Self::Native(isa) => isa.name(),
            Self::Ppc64Be(_) => "ppc64",
            Self::Mips32Le(_) => "mipsel",
            Self::Wasm32(_) => "wasm32",
        }
    }

    #[inline]
    pub(crate) fn abi_layout(self) -> crate::fast::abi::AbiLayout {
        match self {
            #[cfg(not(any(
                target_family = "wasm",
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
                all(target_arch = "mips", target_endian = "little", target_os = "linux")
            )))]
            Self::Native(isa) => {
                if isa.pointer_type() == types::I32 {
                    crate::fast::abi::AbiLayout::NATIVE32
                } else {
                    crate::fast::abi::AbiLayout::NATIVE64
                }
            }
            Self::Ppc64Be(_) => crate::fast::abi::AbiLayout::NATIVE64,
            Self::Mips32Le(_) => crate::fast::abi::AbiLayout::NATIVE32,
            Self::Wasm32(_) => crate::fast::abi::AbiLayout::WASM32,
        }
    }

    #[inline]
    pub(crate) fn is_big_endian(self) -> bool {
        matches!(self, Self::Ppc64Be(_))
    }

    #[inline]
    pub(crate) fn pointer_type(self) -> Type {
        match self {
            #[cfg(not(any(
                target_family = "wasm",
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
                all(target_arch = "mips", target_endian = "little", target_os = "linux")
            )))]
            Self::Native(isa) => isa.pointer_type(),
            Self::Ppc64Be(_) => types::I64,
            Self::Mips32Le(_) | Self::Wasm32(_) => types::I32,
        }
    }

    #[inline]
    pub(crate) fn default_call_conv(self) -> CallConv {
        match self {
            #[cfg(not(any(
                target_family = "wasm",
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
                all(target_arch = "mips", target_endian = "little", target_os = "linux")
            )))]
            Self::Native(isa) => isa.default_call_conv(),
            Self::Ppc64Be(_) | Self::Mips32Le(_) | Self::Wasm32(_) => CallConv::SystemV,
        }
    }

    #[inline]
    pub(crate) fn frontend_config(self) -> TargetFrontendConfig {
        match self {
            #[cfg(not(any(
                target_family = "wasm",
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
                all(target_arch = "mips", target_endian = "little", target_os = "linux")
            )))]
            Self::Native(isa) => isa.frontend_config(),
            Self::Ppc64Be(_) => crate::fast::ppc64_backend::Ppc64BeTarget::frontend_config(),
            Self::Mips32Le(_) => crate::fast::mips_backend::Mips32Target::frontend_config(),
            Self::Wasm32(_) => Wasm32Target::frontend_config(),
        }
    }

    #[inline]
    pub(crate) fn has_native_fma(self) -> bool {
        match self {
            #[cfg(not(any(
                target_family = "wasm",
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
                all(target_arch = "mips", target_endian = "little", target_os = "linux")
            )))]
            Self::Native(isa) => isa.has_native_fma(),
            Self::Ppc64Be(_) => true,
            Self::Mips32Le(_) | Self::Wasm32(_) => false,
        }
    }

    #[inline]
    pub(crate) fn flags_or_isa(self) -> FlagsOrIsa<'a> {
        match self {
            #[cfg(not(any(
                target_family = "wasm",
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
                all(target_arch = "mips", target_endian = "little", target_os = "linux")
            )))]
            Self::Native(isa) => FlagsOrIsa::from(isa),
            Self::Ppc64Be(ppc) => FlagsOrIsa::from(ppc.flags()),
            Self::Mips32Le(mips) => FlagsOrIsa::from(mips.flags()),
            Self::Wasm32(wasm) => FlagsOrIsa::from(wasm.flags()),
        }
    }

    /// Returns `true` when compiling natively with the fast Tier-1 ISA (`opt_level = "none"`).
    #[inline]
    pub(crate) fn is_fast_tier1_opt_none(self) -> bool {
        match self {
            #[cfg(not(any(
                target_family = "wasm",
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
                all(target_arch = "mips", target_endian = "little", target_os = "linux")
            )))]
            Self::Native(isa) => isa.flags().opt_level() == settings::OptLevel::None,
            Self::Ppc64Be(ppc) => !ppc.is_tier2(),
            Self::Mips32Le(mips) => !mips.is_tier2(),
            Self::Wasm32(_) => false,
        }
    }

    #[inline]
    pub(crate) fn supports_simd_128(self) -> bool {
        match self {
            #[cfg(not(any(
                target_family = "wasm",
                all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
                all(target_arch = "mips", target_endian = "little", target_os = "linux")
            )))]
            Self::Native(isa) => match isa.name() {
                "aarch64" | "x64" => true,
                "riscv64" => isa
                    .isa_flags()
                    .iter()
                    .any(|f| f.name == "has_v" && f.as_bool() == Some(true)),
                _ => false,
            },
            Self::Ppc64Be(ppc) => ppc.enable_vmx(),
            // VectorSupport IR lowering currently emits 64-bit heap offsets; MIPS32 O32 uses
            // pure integer GPRs and scalar/loop codegen.
            Self::Mips32Le(_) | Self::Wasm32(_) => false,
        }
    }
}

/// Runs target-independent CLIF CFG optimizations (`prune_redundant_branches` +
/// `forward_constant_jumps` + `thread_constant_branches` + `collapse_boolean_diamonds` + cleanup)
/// shared by both native Cranelift codegen and `wasm32`.
pub(crate) fn optimize_shared_clif(ctx: &mut codegen::Context, flags: &Flags) -> Result<()> {
    ctx.compute_cfg();
    ctx.compute_domtree();
    ctx.eliminate_unreachable_code(flags)
        .map_err(|e| InternalError(format!("CLIF unreachable elimination failed: {e}")))?;
    if flags.opt_level() == settings::OptLevel::None {
        return Ok(());
    }
    ctx.remove_constant_phis(flags)
        .map_err(|e| InternalError(format!("CLIF constant-phi removal failed: {e}")))?;
    ctx.func.dfg.resolve_all_aliases();
    if prune_redundant_branches(ctx) {
        ctx.compute_cfg();
        ctx.compute_domtree();
        ctx.eliminate_unreachable_code(flags)
            .map_err(|e| InternalError(format!("CLIF post-branch-prune cleanup failed: {e}")))?;
        ctx.remove_constant_phis(flags).map_err(|e| {
            InternalError(format!("CLIF post-branch-prune phi cleanup failed: {e}"))
        })?;
        ctx.func.dfg.resolve_all_aliases();
    }

    for _ in 0..4 {
        let forwarded = forward_constant_jumps(ctx);
        if forwarded {
            ctx.compute_cfg();
            ctx.compute_domtree();
            ctx.eliminate_unreachable_code(flags).map_err(|e| {
                InternalError(format!("CLIF post-jump-forward cleanup failed: {e}"))
            })?;
            ctx.remove_constant_phis(flags).map_err(|e| {
                InternalError(format!("CLIF post-jump-forward phi cleanup failed: {e}"))
            })?;
            ctx.func.dfg.resolve_all_aliases();
        }
        let threaded = thread_constant_branches(ctx);
        if threaded {
            ctx.compute_cfg();
            ctx.compute_domtree();
            ctx.eliminate_unreachable_code(flags)
                .map_err(|e| InternalError(format!("CLIF post-jump-thread cleanup failed: {e}")))?;
            ctx.remove_constant_phis(flags).map_err(|e| {
                InternalError(format!("CLIF post-jump-thread phi cleanup failed: {e}"))
            })?;
            ctx.func.dfg.resolve_all_aliases();
            ctx.verify_if(flags).map_err(|e| {
                InternalError(format!("CLIF post-jump-thread verification failed: {e}"))
            })?;
        }
        if !forwarded && !threaded {
            break;
        }
    }

    if collapse_boolean_diamonds(ctx) {
        ctx.compute_cfg();
        ctx.compute_domtree();
        ctx.eliminate_unreachable_code(flags).map_err(|e| {
            InternalError(format!("CLIF post-diamond-collapse cleanup failed: {e}"))
        })?;
        ctx.remove_constant_phis(flags).map_err(|e| {
            InternalError(format!(
                "CLIF post-diamond-collapse phi cleanup failed: {e}"
            ))
        })?;
        ctx.func.dfg.resolve_all_aliases();
        ctx.verify_if(flags).map_err(|e| {
            InternalError(format!(
                "CLIF post-diamond-collapse verification failed: {e}"
            ))
        })?;
    }
    Ok(())
}

fn clear_volatile_mem_flags(dfg: &mut codegen::ir::DataFlowGraph, flags: MemFlags) -> MemFlags {
    let data = dfg.mem_flags[flags];
    if data.volatile() {
        dfg.mem_flags
            .insert(data.with_volatile(false))
            .unwrap_or(flags)
    } else {
        flags
    }
}

/// Rewrites single-threaded `wasm32` `atomic_load`/`atomic_store`/`fence` operations to plain
/// non-volatile `load`/`store`/nop (and strips `volatile` flags from memory accesses) BEFORE
/// Cranelift's `egraph_pass` so alias analysis, GVN/CSE, and LICM can optimize across
/// `CallIc`/`FieldIc`/`satb_active`/safepoint reads and writes without spurious full-barrier
/// serialization (cooperative green threads on `wasm32` only switch at explicit helper `call`s).
fn lower_single_threaded_atomics_for_wasm(func: &mut codegen::ir::Function) {
    let mut to_remove = Vec::new();
    let mut blk_cursor = func.layout.entry_block();
    while let Some(blk) = blk_cursor {
        blk_cursor = func.layout.next_block(blk);
        let mut cursor = func.layout.first_inst(blk);
        while let Some(inst) = cursor {
            cursor = func.layout.next_inst(inst);
            match func.dfg.insts[inst] {
                InstructionData::LoadNoOffset {
                    opcode: Opcode::AtomicLoad,
                    flags,
                    arg,
                } => {
                    let flags = clear_volatile_mem_flags(&mut func.dfg, flags);
                    func.dfg.insts[inst] = InstructionData::Load {
                        opcode: Opcode::Load,
                        flags,
                        arg,
                        offset: Offset32::new(0),
                    };
                }
                InstructionData::StoreNoOffset {
                    opcode: Opcode::AtomicStore,
                    flags,
                    args,
                } => {
                    let flags = clear_volatile_mem_flags(&mut func.dfg, flags);
                    func.dfg.insts[inst] = InstructionData::Store {
                        opcode: Opcode::Store,
                        flags,
                        args,
                        offset: Offset32::new(0),
                    };
                }
                InstructionData::Load { flags, .. }
                | InstructionData::LoadNoOffset { flags, .. }
                | InstructionData::Store { flags, .. }
                | InstructionData::StoreNoOffset { flags, .. } => {
                    let new_flags = clear_volatile_mem_flags(&mut func.dfg, flags);
                    if new_flags != flags {
                        match &mut func.dfg.insts[inst] {
                            InstructionData::Load { flags, .. }
                            | InstructionData::LoadNoOffset { flags, .. }
                            | InstructionData::Store { flags, .. }
                            | InstructionData::StoreNoOffset { flags, .. } => *flags = new_flags,
                            _ => {}
                        }
                    }
                }
                InstructionData::NullAry {
                    opcode: Opcode::Fence,
                } => {
                    to_remove.push(inst);
                }
                _ => {}
            }
        }
    }
    for inst in to_remove {
        func.layout.remove_inst(inst);
    }
}

/// Runs Cranelift's target-independent mid-end optimizer on `ctx` using `target`'s flags.
pub(crate) fn optimize_clif(ctx: &mut codegen::Context, target: &Wasm32Target) -> Result<()> {
    let flags = target.flags();
    ctx.compute_cfg();
    ctx.compute_domtree();
    ctx.verify_if(flags)
        .map_err(|e| InternalError(format!("Wasm CLIF verification failed: {e}")))?;
    ctx.eliminate_unreachable_code(flags)
        .map_err(|e| InternalError(format!("Wasm CLIF unreachable elimination failed: {e}")))?;
    ctx.remove_constant_phis(flags)
        .map_err(|e| InternalError(format!("Wasm CLIF constant-phi removal failed: {e}")))?;
    ctx.func.dfg.resolve_all_aliases();
    lower_single_threaded_atomics_for_wasm(&mut ctx.func);

    if target.is_tier2 || ctx.func.dfg.num_insts() <= 4096 {
        let mut ctrl_plane = ControlPlane::default();
        ctx.egraph_pass(flags, &mut ctrl_plane)
            .map_err(|e| InternalError(format!("Wasm CLIF egraph optimization failed: {e}")))?;
        ctx.compute_cfg();
        ctx.compute_domtree();
        ctx.eliminate_unreachable_code(flags)
            .map_err(|e| InternalError(format!("Wasm CLIF post-egraph cleanup failed: {e}")))?;
        ctx.func.dfg.resolve_all_aliases();
    }

    optimize_shared_clif(ctx, flags)?;

    Ok(())
}

/// Optimizes `ctx` with Cranelift's mid-end and lowers the resulting CLIF function into a
/// standalone WebAssembly binary module (`.wasm`).
pub(crate) fn compile_clif_to_wasm(
    ctx: &mut codegen::Context,
    target: &Wasm32Target,
    helper_decls: &HelperDecls,
    helper_slots: &AHashMap<&'static str, u32>,
    options: WasmEmitOptions,
) -> Result<Vec<u8>> {
    optimize_clif(ctx, target)?;
    lower::lower_function_to_wasm(&ctx.func, &ctx.domtree, helper_decls, helper_slots, options)
}

/// Optimizes and lowers a root function (`ctxs[0]`) together with its bundled intra-module
/// callees (`ctxs[1..]`) into a single multi-function `.wasm` module exporting function `0` as `"f"`.
pub(crate) fn compile_clif_bundle_to_wasm(
    ctxs: &mut [(codegen::Context, WasmEmitOptions)],
    target: &Wasm32Target,
    helper_decls: &HelperDecls,
    helper_slots: &AHashMap<&'static str, u32>,
) -> Result<Vec<u8>> {
    let mut types = emit::WasmTypeTable::default();
    let mut lowered = Vec::with_capacity(ctxs.len());
    let mut any_exc_tag = false;
    for (ctx, options) in ctxs.iter_mut() {
        optimize_clif(ctx, target)?;
        let (body, uses_exc_tag) = lower::lower_function_body(
            &ctx.func,
            &ctx.domtree,
            helper_decls,
            helper_slots,
            &mut types,
            *options,
        )?;
        any_exc_tag |= uses_exc_tag;
        lowered.push(body);
    }
    Ok(emit::encode_multi_function_module(
        types,
        &lowered,
        any_exc_tag,
    ))
}
