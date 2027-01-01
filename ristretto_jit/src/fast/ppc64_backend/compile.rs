//! Target configuration, CLIF mid-end optimization, and compilation entry point for the
//! `PowerPC64` Big-Endian (Power ISA 2.02 + VMX) JIT backend.

use super::{emit, lower, regs, schedule};
use crate::Error::InternalError;
use crate::Result;
use crate::fast::wasm_backend::optimize_shared_clif;
use cranelift::codegen;
use cranelift::codegen::control::ControlPlane;
use cranelift::codegen::isa::{CallConv, TargetFrontendConfig};
use cranelift::codegen::settings::{self, Configurable, Flags};
use regalloc2::{Algorithm, RegallocOptions};
use schedule::PpeFuncStats;
use target_lexicon::PointerWidth;

/// Target `PowerPC64` Linux ABI variant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ppc64Abi {
    /// 64-bit `PowerPC` `ELFv1` ABI (`powerpc64-unknown-linux-gnu`): function pointers reference
    /// 24-byte OPD descriptors `{entry_addr, toc_r2, env_r11}`.
    ElfV1,
    /// 64-bit `PowerPC` `ELFv2` ABI (`powerpc64-unknown-linux-musl`): function pointers are direct
    /// code entry addresses passed in `r12`.
    ElfV2,
}

impl Ppc64Abi {
    /// Returns the host Linux `PowerPC64` ABI (`ElfV2` when `target_abi = "elfv2"`, `ElfV1`
    /// otherwise).
    #[must_use]
    pub const fn host() -> Self {
        #[cfg(target_abi = "elfv2")]
        {
            Self::ElfV2
        }
        #[cfg(not(target_abi = "elfv2"))]
        {
            Self::ElfV1
        }
    }
}

/// Relocation emitted by the `PowerPC64` backend for patching inside `SharedJitArena`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ppc64Reloc {
    /// Byte offset inside [`CompiledPpc64Code::code`].
    pub offset: usize,
    /// Kind of relocation to apply.
    pub kind: Ppc64RelocKind,
}

/// `PowerPC64` relocation kinds patched at publish time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ppc64RelocKind {
    /// Patch a 5-instruction `load_imm64_patchable(r12, addr)` sequence with the runtime helper
    /// address (`ELFv1` OPD pointer or `ELFv2` entry address) for helper slot `index`.
    HelperAddr64 { index: u32 },
    /// Patch a `bl rel24` recursive self-call instruction targeting the start of this function.
    SelfCallRel24,
}

/// Compiled `PowerPC64` big-endian machine code artifact with relocations and Cell PPE metrics.
#[derive(Clone, Debug)]
pub struct CompiledPpc64Code {
    /// Final big-endian machine code bytes (executable prefix + trailing jump tables/const pools).
    pub code: Vec<u8>,
    /// Byte length of the executable instruction prefix (before trailing data pools).
    pub code_len: usize,
    /// Minimum byte alignment required in the executable code arena (`16`).
    pub alignment: u64,
    /// Relocations to patch before flushing the `PowerPC` instruction cache.
    pub relocs: Vec<Ppc64Reloc>,
    /// Target ABI (`ElfV1` or `ElfV2`) this code was emitted for.
    pub abi: Ppc64Abi,
    /// Static Cell PPE dual-issue cycle, stall, and code-size analysis.
    pub ppe_stats: PpeFuncStats,
}

/// Target configuration for Cranelift's target-independent mid-end and CLIF-to-PPC64BE lowering.
#[derive(Clone)]
pub struct Ppc64BeTarget {
    flags: Flags,
    abi: Ppc64Abi,
    is_tier2: bool,
    enable_vmx: bool,
}

impl std::fmt::Debug for Ppc64BeTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ppc64BeTarget")
            .field("opt_level", &self.flags.opt_level())
            .field("abi", &self.abi)
            .field("is_tier2", &self.is_tier2)
            .field("enable_vmx", &self.enable_vmx)
            .finish_non_exhaustive()
    }
}

impl Ppc64BeTarget {
    /// Builds a `Ppc64BeTarget` for the specified tier, ABI, and VMX/AltiVec setting.
    ///
    /// # Errors
    /// Returns an error if Cranelift flag configuration fails.
    pub fn new(is_tier2: bool, abi: Ppc64Abi, enable_vmx: bool) -> Result<Self> {
        let mut flag_builder = settings::builder();
        flag_builder
            .set("opt_level", if is_tier2 { "speed" } else { "none" })
            .map_err(|e| InternalError(format!("failed to set ppc64 opt_level: {e}")))?;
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
            abi,
            is_tier2,
            enable_vmx,
        })
    }

    /// Detects runtime `AltiVec`/VMX availability on Linux `powerpc64` via `AT_HWCAP`.
    #[must_use]
    pub fn host_supports_vmx() -> bool {
        #[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
        {
            const AT_HWCAP: libc::c_ulong = 16;
            const PPC_FEATURE_HAS_ALTIVEC: libc::c_ulong = 0x1000_0000;
            // SAFETY: `getauxval(AT_HWCAP)` is a thread-safe kernel auxv query on Linux.
            let hwcap = unsafe { libc::getauxval(AT_HWCAP) };
            (hwcap & PPC_FEATURE_HAS_ALTIVEC) != 0
        }
        #[cfg(not(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux")))]
        {
            true
        }
    }

    /// Returns the Cranelift [`Flags`] configured for this tier.
    #[inline]
    #[must_use]
    pub const fn flags(&self) -> &Flags {
        &self.flags
    }

    /// Returns the `PowerPC64` Linux ABI variant.
    #[inline]
    #[must_use]
    pub const fn abi(&self) -> Ppc64Abi {
        self.abi
    }

    /// Returns whether this target is Tier-2 (`opt_level = speed` + `regalloc2::Ion`).
    #[inline]
    #[must_use]
    pub const fn is_tier2(&self) -> bool {
        self.is_tier2
    }

    /// Returns whether VMX/`AltiVec` 128-bit SIMD lowering is enabled.
    #[inline]
    #[must_use]
    pub const fn enable_vmx(&self) -> bool {
        self.enable_vmx
    }

    /// Returns the 64-bit [`TargetFrontendConfig`] for `PowerPC64` Linux (64 KiB page alignment).
    #[inline]
    #[must_use]
    pub const fn frontend_config() -> TargetFrontendConfig {
        TargetFrontendConfig {
            default_call_conv: CallConv::SystemV,
            pointer_width: PointerWidth::U64,
            page_size_align_log2: 16,
        }
    }
}

/// Runs Cranelift's target-independent mid-end optimizer on `ctx` while preserving all
/// multi-threaded `PowerPC` atomics and memory barriers.
///
/// # Errors
/// Returns an error if CLIF verification or optimization fails.
pub fn optimize_clif(ctx: &mut codegen::Context, target: &Ppc64BeTarget) -> Result<()> {
    // On 256 MiB PowerPC64 targets (PS3 Linux), skip `egraph_pass` on monstrous (> 6,144-inst)
    // cold decoder switches so egraph union-find tables do not spike peak RSS; all hot JPC DOOM
    // loops and memory accessors are well below this ceiling and still receive full GVN/LICM/DCE.
    const MAX_PPC64_EGRAPH_INSTS: usize = 6_144;

    let flags = target.flags();
    ctx.compute_cfg();
    ctx.compute_domtree();
    ctx.verify_if(flags)
        .map_err(|e| InternalError(format!("PPC64 CLIF verification failed: {e}")))?;
    ctx.eliminate_unreachable_code(flags)
        .map_err(|e| InternalError(format!("PPC64 CLIF unreachable elimination failed: {e}")))?;
    ctx.remove_constant_phis(flags)
        .map_err(|e| InternalError(format!("PPC64 CLIF constant-phi removal failed: {e}")))?;
    ctx.func.dfg.resolve_all_aliases();

    let num_insts = ctx.func.dfg.num_insts();
    let run_egraph = if cfg!(all(
        target_arch = "powerpc64",
        target_endian = "big",
        target_os = "linux"
    )) {
        (target.is_tier2() && num_insts <= MAX_PPC64_EGRAPH_INSTS) || num_insts <= 2048
    } else {
        target.is_tier2() || num_insts <= 2048
    };
    if run_egraph {
        let mut ctrl_plane = ControlPlane::default();
        ctx.egraph_pass(flags, &mut ctrl_plane)
            .map_err(|e| InternalError(format!("PPC64 CLIF egraph optimization failed: {e}")))?;
        ctx.compute_cfg();
        ctx.compute_domtree();
        ctx.eliminate_unreachable_code(flags)
            .map_err(|e| InternalError(format!("PPC64 CLIF post-egraph cleanup failed: {e}")))?;
        ctx.func.dfg.resolve_all_aliases();
    }

    optimize_shared_clif(ctx, flags)?;
    Ok(())
}

/// Optimizes `ctx` with Cranelift's mid-end, lowers to `PowerPC64` `VCode`, allocates registers
/// via [`regalloc2`], schedules for Cell PPE, and emits strict Power ISA 2.02 + VMX machine code.
///
/// # Errors
/// Returns an error if optimization, lowering, register allocation, or code emission fails.
pub fn compile_clif_to_ppc64(
    ctx: &mut codegen::Context,
    target: &Ppc64BeTarget,
) -> Result<CompiledPpc64Code> {
    // On 256 MiB PowerPC64 targets, use linear-memory `Fastalloc` on giant (> 8,192-VCode-inst)
    // cold methods so `Ion`'s bundle-splitting arena never spikes RSS; all hot JPC DOOM loops
    // stay well below this threshold and receive full `Ion` graph coloring.
    const MAX_PPC64_ION_INSTS: usize = 8_192;

    optimize_clif(ctx, target)?;
    let vcode = lower::lower_clif_to_vcode(&ctx.func)?;
    // Release Cranelift's DFG/CFG/domtree/egraph allocations before `regalloc2` allocates its
    // live-range working set so their peak memory footprints never overlap (critical on 256 MiB
    // PlayStation 3 Linux).
    *ctx = codegen::Context::new();
    let env = regs::machine_env();
    let use_ion = if cfg!(all(
        target_arch = "powerpc64",
        target_endian = "big",
        target_os = "linux"
    )) {
        target.is_tier2() && regalloc2::Function::num_insts(&vcode) <= MAX_PPC64_ION_INSTS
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
        .map_err(|e| InternalError(format!("PPC64 regalloc2 failed: {e:?}")))?;
    emit::emit_vcode_to_ppc64(&vcode, &output, target.abi())
}
