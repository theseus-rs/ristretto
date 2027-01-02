//! Target configuration, CLIF mid-end optimization, and compilation entry point for the
//! MIPS32 O32 little-endian (`PlayStation` 2 R5900 compatible) JIT backend.

use super::schedule::EeFuncStats;
use super::softfloat::MipsBuiltin;
use super::{emit, lower, regs};
use crate::Error::InternalError;
use crate::Result;
use crate::fast::wasm_backend::optimize_shared_clif;
use cranelift::codegen;
use cranelift::codegen::control::ControlPlane;
use cranelift::codegen::isa::{CallConv, TargetFrontendConfig};
use cranelift::codegen::settings::{self, Configurable, Flags};
use regalloc2::{Algorithm, RegallocOptions};
use target_lexicon::PointerWidth;

/// Relocation emitted by the MIPS32 backend for patching inside `SharedJitArena`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MipsReloc {
    /// Byte offset inside [`CompiledMipsCode::code`].
    pub offset: usize,
    /// Kind of 32-bit `lui`/`ori` `$t9` relocation to apply.
    pub kind: MipsRelocKind,
}

/// MIPS32 relocation kinds patched at publish time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MipsRelocKind {
    /// Patch a 2-instruction `lui $t9, hi; ori $t9, $t9, lo` with runtime VM helper `index`.
    HelperAddr32 { index: u32 },
    /// Patch a 2-instruction `lui $t9, hi; ori $t9, $t9, lo` with internal soft-float/atomic builtin.
    BuiltinAddr32 { builtin: MipsBuiltin },
    /// Patch a 2-instruction `lui $t9, hi; ori $t9, $t9, lo` with offset 0 of this function.
    SelfAddr32,
}

/// Compiled MIPS32 O32 little-endian machine code artifact with relocations and R5900 metrics.
#[derive(Clone, Debug)]
pub struct CompiledMipsCode {
    /// Final little-endian machine code bytes (executable prefix + trailing jump tables).
    pub code: Vec<u8>,
    /// Byte length of the executable instruction prefix (before trailing jump-table data).
    pub code_len: usize,
    /// Minimum byte alignment required in the executable code arena (`16`).
    pub alignment: u64,
    /// Relocations to patch before calling Linux `SYS_cacheflush`.
    pub relocs: Vec<MipsReloc>,
    /// Static `PlayStation` 2 R5900 dual-issue cycle, stall, delay-slot, and ISA audit metrics.
    pub ee_stats: EeFuncStats,
}

/// Target configuration for Cranelift's target-independent mid-end and CLIF-to-MIPS32 lowering.
#[derive(Clone)]
pub struct Mips32Target {
    flags: Flags,
    is_tier2: bool,
}

impl std::fmt::Debug for Mips32Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mips32Target")
            .field("opt_level", &self.flags.opt_level())
            .field("is_tier2", &self.is_tier2)
            .finish_non_exhaustive()
    }
}

impl Mips32Target {
    /// Builds a `Mips32Target` for Tier-1 (`opt_level = none`) or Tier-2 (`opt_level = speed`).
    ///
    /// # Errors
    /// Returns an error if Cranelift flag configuration fails.
    pub fn new(is_tier2: bool) -> Result<Self> {
        let mut flag_builder = settings::builder();
        flag_builder
            .set("opt_level", if is_tier2 { "speed" } else { "none" })
            .map_err(|e| InternalError(format!("failed to set mips32 opt_level: {e}")))?;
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

    #[inline]
    #[must_use]
    pub const fn flags(&self) -> &Flags {
        &self.flags
    }

    #[inline]
    #[must_use]
    pub const fn is_tier2(&self) -> bool {
        self.is_tier2
    }

    /// Returns the 32-bit [`TargetFrontendConfig`] for MIPS32 Linux (4 KiB page alignment).
    #[inline]
    #[must_use]
    pub const fn frontend_config() -> TargetFrontendConfig {
        TargetFrontendConfig {
            default_call_conv: CallConv::SystemV,
            pointer_width: PointerWidth::U32,
            page_size_align_log2: 12,
        }
    }
}

/// Runs Cranelift's target-independent mid-end optimizer on `ctx` with bounded egraph thresholds
/// on 128 MiB / 32 MiB MIPS targets to keep peak RSS strictly bounded.
///
/// # Errors
/// Returns an error if CLIF verification or optimization fails.
pub fn optimize_clif(ctx: &mut codegen::Context, target: &Mips32Target) -> Result<()> {
    // Bound egraph union-find RAM on 128 MiB / 32 MiB PS2 Linux while preserving full Tier-2
    // GVN/LICM/DCE on all hot JPC DOOM loops and memory accessors.
    const MAX_MIPS_EGRAPH_INSTS: usize = 4_096;

    let flags = target.flags();
    ctx.compute_cfg();
    ctx.compute_domtree();
    ctx.verify_if(flags)
        .map_err(|e| InternalError(format!("MIPS32 CLIF verification failed: {e}")))?;
    ctx.eliminate_unreachable_code(flags)
        .map_err(|e| InternalError(format!("MIPS32 CLIF unreachable elimination failed: {e}")))?;
    ctx.remove_constant_phis(flags)
        .map_err(|e| InternalError(format!("MIPS32 CLIF constant-phi removal failed: {e}")))?;
    ctx.func.dfg.resolve_all_aliases();

    let num_insts = ctx.func.dfg.num_insts();
    let run_egraph = if cfg!(target_arch = "mips") {
        (target.is_tier2() && num_insts <= MAX_MIPS_EGRAPH_INSTS) || num_insts <= 1_536
    } else {
        target.is_tier2() || num_insts <= 1_536
    };
    if run_egraph {
        let mut ctrl_plane = ControlPlane::default();
        ctx.egraph_pass(flags, &mut ctrl_plane)
            .map_err(|e| InternalError(format!("MIPS32 CLIF egraph optimization failed: {e}")))?;
        ctx.compute_cfg();
        ctx.compute_domtree();
        ctx.eliminate_unreachable_code(flags)
            .map_err(|e| InternalError(format!("MIPS32 CLIF post-egraph cleanup failed: {e}")))?;
        ctx.func.dfg.resolve_all_aliases();
    }

    optimize_shared_clif(ctx, flags)?;
    Ok(())
}

/// Compiles CLIF IR in `ctx` into strict R5900-legal MIPS32 O32 little-endian machine code.
///
/// Runs Cranelift's mid-end optimizer, lowers to MIPS32 O32 `VCode`, allocates GPRs via
/// [`regalloc2`], and schedules for `PlayStation` 2's R5900 Emotion Engine.
///
/// # Errors
/// Returns an error if optimization, lowering, register allocation, or code emission fails.
pub fn compile_clif_to_mips(
    ctx: &mut codegen::Context,
    target: &Mips32Target,
) -> Result<CompiledMipsCode> {
    const MAX_MIPS_ION_INSTS: usize = 6_144;

    optimize_clif(ctx, target)?;
    let vcode = lower::lower_clif_to_vcode(&ctx.func)?;
    // Release Cranelift's DFG/CFG/domtree/egraph allocations before `regalloc2` runs so their
    // peak RAM footprints never overlap (critical on 128 MiB / 32 MiB PS2 Linux).
    *ctx = codegen::Context::new();
    let env = regs::machine_env();
    let use_ion = if cfg!(target_arch = "mips") {
        target.is_tier2() && regalloc2::Function::num_insts(&vcode) <= MAX_MIPS_ION_INSTS
    } else {
        target.is_tier2()
    };
    let options = RegallocOptions {
        verbose_log: false,
        validate_ssa: cfg!(debug_assertions),
        algorithm: if use_ion {
            Algorithm::Ion
        } else {
            Algorithm::Fastalloc
        },
    };
    let output = regalloc2::run(&vcode, env, &options)
        .map_err(|e| InternalError(format!("MIPS32 regalloc2 failed: {e:?}")))?;
    emit::emit_vcode_to_mips(&vcode, &output)
}
