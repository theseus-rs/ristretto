//! Shared chunked executable memory arena and [`JITModule`] owner for
//! [`FastCompiler`](super::FastCompiler).
//!
//! Instead of allocating one [`JITModule`] (and at least one `mmap`/`VirtualAlloc` region) per
//! compiled Java method, a [`FastCompiler`](super::FastCompiler) shares a single [`SharedJitArena`]
//! backed by a [`ChunkedArenaProvider`].
//!
//! ## W^X & Thread-Safety Guarantees
//!
//! Each chunk inside [`ChunkedArenaProvider`] is a Cranelift [`ArenaMemoryProvider`] backed by a
//! contiguous `PROT_NONE` / `PAGE_NOACCESS` virtual region. Within a chunk, finalized segments are
//! immutable: once a segment is flushed and flipped from `RW` to `RX`, `ArenaMemoryProvider` marks
//! `segment.finalized = true` and never writes to or re-protects those pages again. Subsequent
//! compilations allocate brand-new page-aligned segments from the remaining uncommitted/unprotected
//! tail of the chunk, flipping only those new pages `NONE -> RW -> RX`. Already-executing code
//! pages are therefore never flipped back to writable while other threads are executing them.
//!
//! ## Lock-Free Parallel Compilation
//!
//! All 26 runtime helper symbols are declared once when the [`SharedJitArena`] is initialized,
//! producing immutable [`HelperDecls`]. Threads build Cranelift IR, run the verifier, and execute
//! Cranelift machine-code lowering (`Context::compile`) completely in parallel without holding the
//! arena mutex. The mutex is acquired only briefly to declare an anonymous function, copy the
//! compiled bytes into the arena, apply relocations, and finalize the new pages.
//!
//! ## Deterministic Cleanup
//!
//! Both [`FastCompiler`](super::FastCompiler) and every [`FastFunction`](super::abi::FastFunction) compiled from the
//! arena hold an [`Arc<SharedJitArena>`]. When the last handle drops (e.g. when the VM shuts down),
//! [`SharedJitArena::drop`] invokes [`JITModule::free_memory`], releasing every OS mapping cleanly
//! with zero leaks.

#[cfg(not(target_family = "wasm"))]
use crate::Error::InternalError;
use crate::Result;
use crate::fast::abi::symbols;
use crate::fast::compiler::FastHelpers;
#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
use crate::fast::compiler::{jit_cos, jit_drem, jit_frem, jit_sin};
#[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
use crate::fast::mips_backend::encode::CodeSink as MipsCodeSink;
#[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
use crate::fast::mips_backend::regs::Gpr as MipsGpr;
#[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
use crate::fast::mips_backend::softfloat::{mips_cos, mips_drem, mips_frem, mips_sin};
#[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
use crate::fast::mips_backend::{CompiledMipsCode, Mips32Target, MipsRelocKind};
#[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
use crate::fast::ppc64_backend::encode::CodeSink;
#[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
use crate::fast::ppc64_backend::regs::Gpr;
#[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
use crate::fast::ppc64_backend::{CompiledPpc64Code, Ppc64BeTarget, Ppc64RelocKind};
use crate::fast::wasm_backend::CompileTarget;
#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
use cranelift::codegen::MachReloc;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use cranelift::codegen::binemit::Reloc;
use cranelift::codegen::ir::{
    ArgumentExtension, ArgumentPurpose, ExtFuncData, ExternalName, Function, UserExternalName,
};
#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
use cranelift::codegen::isa::OwnedTargetIsa;
#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
use cranelift::jit::{
    ArenaMemoryProvider, BranchProtection, JITBuilder, JITMemoryKind, JITMemoryProvider, JITModule,
};
#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
use cranelift::module::{
    Linkage, Module, ModuleReloc, ModuleRelocTarget, ModuleResult, default_libcall_names,
};
use cranelift::prelude::*;
#[cfg(not(target_family = "wasm"))]
use std::fmt::{Debug, Formatter};
#[cfg(not(target_family = "wasm"))]
use std::io;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::Ordering;

/// Dedicated `UserExternalName` namespace for direct intra-function recursive self-calls
/// (`colocated: true`), remapped to `ModuleRelocTarget::FunctionOffset(func_id, 0)` on publish.
pub(crate) const SELF_CALL_NAMESPACE: u32 = 1;

#[cfg(not(target_family = "wasm"))]
/// Starting size for the first executable arena chunk (512 KiB).
///
/// Kept moderate because `region::alloc` uses `MEM_RESERVE | MEM_COMMIT` on Windows, so overly
/// large initial reservations would consume commit charge up front.
const INITIAL_CHUNK_BYTES: usize = 512 * 1024;

#[cfg(not(target_family = "wasm"))]
/// Maximum size for each dynamically grown executable arena chunk (4 MiB).
const MAX_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// Shared observability counters for a [`FastCompiler`](super::FastCompiler)'s arena allocations.
#[derive(Debug, Default)]
pub(crate) struct ArenaStats {
    /// Number of currently live OS executable chunks across arenas owned by this compiler.
    pub(crate) live_chunks: Arc<AtomicUsize>,
    /// Total number of OS executable chunks ever allocated by this compiler.
    pub(crate) allocated_chunks: Arc<AtomicUsize>,
    /// Number of `JITModule` arenas created by this compiler.
    pub(crate) module_count: AtomicUsize,
    /// Total number of Java methods finalized into machine code by this compiler.
    pub(crate) compiled_functions: AtomicUsize,
}

/// Growable multi-chunk [`JITMemoryProvider`] built on Cranelift's [`ArenaMemoryProvider`].
#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
struct ChunkedArenaProvider {
    chunks: Vec<ArenaMemoryProvider>,
    /// Index of the first chunk that may hold newly allocated, unfinalized segments.
    dirty_from: usize,
    next_chunk_size: usize,
    live_chunks: Arc<AtomicUsize>,
    allocated_chunks: Arc<AtomicUsize>,
}

#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
impl ChunkedArenaProvider {
    fn new(live_chunks: Arc<AtomicUsize>, allocated_chunks: Arc<AtomicUsize>) -> Self {
        Self {
            chunks: Vec::new(),
            dirty_from: 0,
            next_chunk_size: INITIAL_CHUNK_BYTES,
            live_chunks,
            allocated_chunks,
        }
    }

    fn push_chunk(&mut self, min_size: usize) -> io::Result<()> {
        let reserve = self.next_chunk_size.max(min_size);
        let chunk = ArenaMemoryProvider::new_with_size(reserve).map_err(io::Error::other)?;
        self.chunks.push(chunk);
        self.next_chunk_size = self.next_chunk_size.saturating_mul(2).min(MAX_CHUNK_BYTES);
        self.live_chunks.fetch_add(1, Ordering::Relaxed);
        self.allocated_chunks.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
impl JITMemoryProvider for ChunkedArenaProvider {
    fn allocate(&mut self, size: usize, align: u64, kind: JITMemoryKind) -> io::Result<*mut u8> {
        let clone_kind = |k: &JITMemoryKind| match k {
            JITMemoryKind::Executable => JITMemoryKind::Executable,
            JITMemoryKind::Writable => JITMemoryKind::Writable,
            JITMemoryKind::ReadOnly => JITMemoryKind::ReadOnly,
        };
        if let Some(last) = self.chunks.last_mut()
            && let Ok(ptr) = last.allocate(size, align, clone_kind(&kind))
        {
            let idx = self.chunks.len().saturating_sub(1);
            self.dirty_from = self.dirty_from.min(idx);
            return Ok(ptr);
        }

        self.push_chunk(size)?;
        let idx = self.chunks.len().saturating_sub(1);
        let Some(last) = self.chunks.last_mut() else {
            return Err(io::Error::other("missing newly allocated JIT arena chunk"));
        };
        self.dirty_from = self.dirty_from.min(idx);
        last.allocate(size, align, kind)
    }

    unsafe fn free_memory(&mut self) {
        let freed = self.chunks.len();
        for chunk in &mut self.chunks {
            // SAFETY: caller guarantees no code in this arena is executing or will be called again.
            unsafe {
                chunk.free_memory();
            }
        }
        self.chunks.clear();
        self.dirty_from = 0;
        if freed > 0 {
            self.live_chunks.fetch_sub(freed, Ordering::Relaxed);
        }
    }

    fn finalize(&mut self, branch_protection: BranchProtection) -> ModuleResult<()> {
        if let Some(dirty_chunks) = self.chunks.get_mut(self.dirty_from..) {
            for chunk in dirty_chunks {
                chunk.finalize(branch_protection)?;
            }
        }
        self.dirty_from = self.chunks.len();
        Ok(())
    }
}

/// Pre-declared external runtime helper metadata stored once per [`SharedJitArena`] or Wasm JIT.
#[derive(Clone)]
struct HelperDecl {
    index: u32,
    signature: Signature,
}

impl HelperDecl {
    fn import_into(&self, func: &mut Function) -> codegen::ir::FuncRef {
        let signature = func.import_signature(self.signature.clone());
        let user_name_ref = func.declare_imported_user_function(UserExternalName {
            namespace: 0,
            index: self.index,
        });
        func.import_function(ExtFuncData {
            name: ExternalName::user(user_name_ref),
            signature,
            colocated: false,
            patchable: false,
        })
    }
}

/// Immutable table of pre-declared helper IDs and Cranelift [`Signature`]s.
///
/// Because every helper uses `Linkage::Import` (or static table slots on `wasm32`), any thread
/// can import all helpers into its own [`Function`] lock-free without touching the `JITModule`.
#[derive(Clone)]
pub(crate) struct HelperDecls {
    symbol_names: Vec<&'static str>,
    safepoint_poll: HelperDecl,
    satb_barrier: HelperDecl,
    card_mark_slow: HelperDecl,
    alloc_object_slow: HelperDecl,
    newarray_slow: HelperDecl,
    anewarray_slow: HelperDecl,
    multianewarray_slow: HelperDecl,
    getfield_slow: HelperDecl,
    putfield_slow: HelperDecl,
    getstatic_slow: HelperDecl,
    putstatic_slow: HelperDecl,
    aastore_slow: HelperDecl,
    checkcast_slow: HelperDecl,
    instanceof_slow: HelperDecl,
    ldc_slow: HelperDecl,
    invoke_slow: HelperDecl,
    invokedynamic_slow: HelperDecl,
    monitorenter: HelperDecl,
    monitorenter_static: HelperDecl,
    monitorexit: HelperDecl,
    throw_npe: HelperDecl,
    throw_aioobe: HelperDecl,
    throw_arith: HelperDecl,
    throw_stack_overflow: HelperDecl,
    athrow: HelperDecl,
    exception_matches: HelperDecl,
    take_exception: HelperDecl,
    call_sync_intrinsic: HelperDecl,
    deopt_trap: HelperDecl,
    frem: HelperDecl,
    drem: HelperDecl,
    sin: HelperDecl,
    cos: HelperDecl,
}

impl HelperDecls {
    #[expect(
        clippy::too_many_lines,
        reason = "declares all 26 fixed runtime helper signatures in one table"
    )]
    fn build<F>(target: CompileTarget<'_>, mut declare: F) -> Result<Self>
    where
        F: FnMut(&'static str, Signature) -> Result<u32>,
    {
        let ptr = target.pointer_type();
        let call_conv = target.default_call_conv();
        let mut symbol_names: Vec<&'static str> = Vec::with_capacity(33);
        let mut decl =
            |name: &'static str, params: &[Type], returns: &[Type]| -> Result<HelperDecl> {
                let mut sig = Signature::new(call_conv);
                // Every `types::I32` parameter/return in `HelperDecls` corresponds to a signed
                // Rust `i32` (`extern "C"`), which PowerPC64 ELFv1/ELFv2 requires callers to
                // sign-extend to 64 bits.
                let abi_param = |ty: Type| AbiParam {
                    value_type: ty,
                    purpose: ArgumentPurpose::Normal,
                    extension: if ty == types::I32 {
                        ArgumentExtension::Sext
                    } else {
                        ArgumentExtension::None
                    },
                };
                for &p in params {
                    sig.params.push(abi_param(p));
                }
                for &r in returns {
                    sig.returns.push(abi_param(r));
                }
                let index = declare(name, sig.clone())?;
                if usize::try_from(index).ok() == Some(symbol_names.len()) {
                    symbol_names.push(name);
                }
                Ok(HelperDecl {
                    index,
                    signature: sig,
                })
            };

        let safepoint_poll = decl(symbols::SAFEPOINT_POLL, &[ptr], &[])?;
        let satb_barrier = decl(symbols::SATB_BARRIER, &[ptr, types::I64], &[])?;
        let card_mark_slow = decl(symbols::CARD_MARK_SLOW, &[ptr, types::I64, types::I64], &[])?;
        let alloc_object_slow = decl(
            symbols::ALLOC_OBJECT_SLOW,
            &[ptr, types::I32, ptr, types::I32, ptr, ptr],
            &[types::I64],
        )?;
        let newarray_slow = decl(
            symbols::NEWARRAY_SLOW,
            &[ptr, types::I32, types::I32, types::I32],
            &[types::I64],
        )?;
        let anewarray_slow = decl(
            symbols::ANEWARRAY_SLOW,
            &[ptr, types::I32, ptr, types::I32, types::I32, ptr, ptr],
            &[types::I64],
        )?;
        let multianewarray_slow = decl(
            symbols::MULTIANEWARRAY_SLOW,
            &[ptr, types::I32, ptr, types::I32, ptr, types::I32],
            &[types::I64],
        )?;
        let getfield_slow = decl(
            symbols::GETFIELD_SLOW,
            &[ptr, types::I32, ptr, types::I32, types::I64, ptr, ptr],
            &[types::I64],
        )?;
        let putfield_slow = decl(
            symbols::PUTFIELD_SLOW,
            &[
                ptr,
                types::I32,
                ptr,
                types::I32,
                types::I64,
                types::I64,
                ptr,
                ptr,
            ],
            &[],
        )?;
        let getstatic_slow = decl(
            symbols::GETSTATIC_SLOW,
            &[ptr, types::I32, ptr, types::I32, ptr, ptr],
            &[types::I64],
        )?;
        let putstatic_slow = decl(
            symbols::PUTSTATIC_SLOW,
            &[ptr, types::I32, ptr, types::I32, types::I64, ptr, ptr],
            &[],
        )?;
        let aastore_slow = decl(
            symbols::AASTORE_SLOW,
            &[ptr, types::I32, types::I64, types::I32, types::I64, ptr],
            &[],
        )?;
        let checkcast_slow = decl(
            symbols::CHECKCAST_SLOW,
            &[ptr, types::I32, ptr, types::I32, types::I64, ptr, ptr],
            &[],
        )?;
        let instanceof_slow = decl(
            symbols::INSTANCEOF_SLOW,
            &[ptr, types::I32, ptr, types::I32, types::I64, ptr, ptr],
            &[types::I32],
        )?;
        let ldc_slow = decl(
            symbols::LDC_SLOW,
            &[ptr, types::I32, ptr, types::I32, ptr, ptr],
            &[types::I64],
        )?;
        let invoke_slow = decl(symbols::INVOKE_SLOW, &[ptr, ptr, ptr], &[types::I64])?;
        let invokedynamic_slow = decl(
            symbols::INVOKEDYNAMIC_SLOW,
            &[
                ptr,
                types::I32,
                ptr,
                ptr,
                types::I32,
                ptr,
                ptr,
                ptr,
                types::I32,
            ],
            &[types::I64],
        )?;
        let monitorenter = decl(symbols::MONITORENTER, &[ptr, types::I32, types::I64], &[])?;
        let monitorenter_static = decl(symbols::MONITORENTER_STATIC, &[ptr, ptr], &[types::I64])?;
        let monitorexit = decl(symbols::MONITOREXIT, &[ptr, types::I32, types::I64], &[])?;
        let throw_npe = decl(symbols::THROW_NPE, &[ptr, types::I32], &[])?;
        let throw_aioobe = decl(
            symbols::THROW_AIOOBE,
            &[ptr, types::I32, types::I32, types::I32],
            &[],
        )?;
        let throw_arith = decl(symbols::THROW_ARITH, &[ptr, types::I32], &[])?;
        let throw_stack_overflow = decl(symbols::THROW_STACK_OVERFLOW, &[ptr, types::I32], &[])?;
        let athrow = decl(symbols::ATHROW, &[ptr, types::I32, types::I64], &[])?;
        let exception_matches = decl(
            symbols::EXCEPTION_MATCHES,
            &[ptr, ptr, types::I32],
            &[types::I32],
        )?;
        let take_exception = decl(symbols::TAKE_EXCEPTION, &[ptr], &[types::I64])?;
        let call_sync_intrinsic = decl(
            symbols::CALL_SYNC_INTRINSIC,
            &[ptr, ptr, ptr],
            &[types::I64],
        )?;
        let deopt_trap = decl(symbols::DEOPT_TRAP, &[ptr, ptr, ptr], &[types::I64])?;
        let frem = decl(symbols::FREM, &[types::F32, types::F32], &[types::F32])?;
        let drem = decl(symbols::DREM, &[types::F64, types::F64], &[types::F64])?;
        let sin = decl(symbols::SIN, &[types::F64], &[types::F64])?;
        let cos = decl(symbols::COS, &[types::F64], &[types::F64])?;

        Ok(Self {
            symbol_names,
            safepoint_poll,
            satb_barrier,
            card_mark_slow,
            alloc_object_slow,
            newarray_slow,
            anewarray_slow,
            multianewarray_slow,
            getfield_slow,
            putfield_slow,
            getstatic_slow,
            putstatic_slow,
            aastore_slow,
            checkcast_slow,
            instanceof_slow,
            ldc_slow,
            invoke_slow,
            invokedynamic_slow,
            monitorenter,
            monitorenter_static,
            monitorexit,
            throw_npe,
            throw_aioobe,
            throw_arith,
            throw_stack_overflow,
            athrow,
            exception_matches,
            take_exception,
            call_sync_intrinsic,
            deopt_trap,
            frem,
            drem,
            sin,
            cos,
        })
    }

    /// Creates sequential helper declarations (`index = 0..N`) for Wasm backend compilation and
    /// offline cross-target codegen verification.
    pub(crate) fn for_target(target: CompileTarget<'_>) -> Result<Self> {
        let mut next_id = 0u32;
        Self::build(target, |_name, _sig| {
            let id = next_id;
            next_id = next_id.saturating_add(1);
            Ok(id)
        })
    }

    /// Resolves a sequential helper `UserExternalName::index` back to its runtime symbol name.
    #[must_use]
    pub(crate) fn symbol_name(&self, index: u32) -> Option<&'static str> {
        self.symbol_names.get(usize::try_from(index).ok()?).copied()
    }

    pub(crate) fn import_call_sync_intrinsic(&self, func: &mut Function) -> codegen::ir::FuncRef {
        self.call_sync_intrinsic.import_into(func)
    }

    pub(crate) fn import_into(&self, func: &mut Function) -> FastHelpers {
        FastHelpers {
            safepoint_poll: self.safepoint_poll.import_into(func),
            satb_barrier: self.satb_barrier.import_into(func),
            card_mark_slow: self.card_mark_slow.import_into(func),
            alloc_object_slow: self.alloc_object_slow.import_into(func),
            newarray_slow: self.newarray_slow.import_into(func),
            anewarray_slow: self.anewarray_slow.import_into(func),
            multianewarray_slow: self.multianewarray_slow.import_into(func),
            getfield_slow: self.getfield_slow.import_into(func),
            putfield_slow: self.putfield_slow.import_into(func),
            getstatic_slow: self.getstatic_slow.import_into(func),
            putstatic_slow: self.putstatic_slow.import_into(func),
            aastore_slow: self.aastore_slow.import_into(func),
            checkcast_slow: self.checkcast_slow.import_into(func),
            instanceof_slow: self.instanceof_slow.import_into(func),
            ldc_slow: self.ldc_slow.import_into(func),
            invoke_slow: self.invoke_slow.import_into(func),
            invokedynamic_slow: self.invokedynamic_slow.import_into(func),
            monitorenter: self.monitorenter.import_into(func),
            monitorenter_static: self.monitorenter_static.import_into(func),
            monitorexit: self.monitorexit.import_into(func),
            throw_npe: self.throw_npe.import_into(func),
            throw_aioobe: self.throw_aioobe.import_into(func),
            throw_arith: self.throw_arith.import_into(func),
            throw_stack_overflow: self.throw_stack_overflow.import_into(func),
            athrow: self.athrow.import_into(func),
            exception_matches: self.exception_matches.import_into(func),
            take_exception: self.take_exception.import_into(func),
            deopt_trap: self.deopt_trap.import_into(func),
            frem: self.frem.import_into(func),
            drem: self.drem.import_into(func),
            sin: self.sin.import_into(func),
            cos: self.cos.import_into(func),
        }
    }
}

/// Flushes the data cache to PoU and invalidates the instruction cache for `[ptr, ptr + len)`
/// on ARM64 Linux using the architectural `CTR_EL0` / `DC CVAU` / `IC IVAU` sequence.
///
/// Using inline assembly avoids an external link dependency on libgcc's `__clear_cache`, which
/// is unavailable on static `aarch64-unknown-linux-musl` targets.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
unsafe fn flush_aarch64_icache(ptr: *const u8, len: usize) {
    use std::arch::asm;
    use std::sync::atomic::AtomicU64;

    if len == 0 {
        return;
    }

    // Bit 31 of CTR_EL0 is RES1, so 0 indicates uninitialized.
    static CTR_EL0: AtomicU64 = AtomicU64::new(0);
    let mut ctr = CTR_EL0.load(Ordering::Relaxed);
    if ctr == 0 {
        // SAFETY: `CTR_EL0` is readable from EL0 on Linux ARM64 (the kernel traps and emulates a
        // system-wide safe value across heterogeneous cores).
        unsafe {
            asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags));
        }
        CTR_EL0.store(ctr, Ordering::Relaxed);
    }

    let idc = (ctr & (1 << 28)) != 0;
    let dic = (ctr & (1 << 29)) != 0;
    let dmin_line = 4u64 << ((ctr >> 16) & 15);
    let imin_line = 4u64 << (ctr & 15);

    let start = ptr.addr() as u64;
    let end = start.saturating_add(len as u64);

    if !idc {
        let mut addr = start - (start % dmin_line);
        while addr < end {
            // SAFETY: caller guarantees `[ptr, ptr + len)` is a mapped executable region.
            unsafe {
                asm!("dc cvau, {}", in(reg) addr, options(nostack, preserves_flags));
            }
            addr = addr.saturating_add(dmin_line);
        }
    }
    // SAFETY: inner-shareable data synchronization barrier before instruction invalidation.
    unsafe {
        asm!("dsb ish", options(nostack, preserves_flags));
    }

    if !dic {
        let mut addr = start - (start % imin_line);
        while addr < end {
            // SAFETY: caller guarantees `[ptr, ptr + len)` is a mapped executable region.
            unsafe {
                asm!("ic ivau, {}", in(reg) addr, options(nostack, preserves_flags));
            }
            addr = addr.saturating_add(imin_line);
        }
        // SAFETY: inner-shareable data synchronization barrier after instruction invalidation.
        unsafe {
            asm!("dsb ish", options(nostack, preserves_flags));
        }
    }
    // SAFETY: instruction synchronization barrier before executing newly written instructions.
    unsafe {
        asm!("isb", options(nostack, preserves_flags));
    }
}

/// Flushes the data cache (`dcbst`) from `write_ptr` and invalidates the instruction cache
/// (`icbi`) for `exec_ptr` across `len` bytes using strict Power ISA 2.02 instructions (32-byte
/// stride, compatible with both 32-byte and 128-byte cache lines on `PowerPC` 970 and Cell PPE).
#[cfg(all(target_os = "linux", target_arch = "powerpc64", target_endian = "big"))]
unsafe fn flush_ppc64_icache(write_ptr: *const u8, exec_ptr: *const u8, len: usize) {
    use std::arch::asm;

    const STRIDE: usize = 32;
    if len == 0 {
        return;
    }

    let write_start = write_ptr.addr() & !(STRIDE - 1);
    let write_end = write_ptr.addr().saturating_add(len);
    let mut addr = write_start;
    while addr < write_end {
        // SAFETY: caller guarantees `[write_ptr, write_ptr + len)` is a valid mapped memory region.
        unsafe {
            asm!("dcbst 0, {}", in(reg) addr, options(nostack, preserves_flags));
        }
        addr = addr.saturating_add(STRIDE);
    }
    // SAFETY: Power ISA 2.02 heavyweight `sync` orders all `dcbst` updates globally before `icbi`.
    unsafe {
        asm!("sync", options(nostack, preserves_flags));
    }

    let exec_start = exec_ptr.addr() & !(STRIDE - 1);
    let exec_end = exec_ptr.addr().saturating_add(len);
    let mut iaddr = exec_start;
    while iaddr < exec_end {
        // SAFETY: caller guarantees `[exec_ptr, exec_ptr + len)` is a valid mapped executable region.
        unsafe {
            asm!("icbi 0, {}", in(reg) iaddr, options(nostack, preserves_flags));
        }
        iaddr = iaddr.saturating_add(STRIDE);
    }
    // SAFETY: Power ISA 2.02 Book II §1.8.2 requires `sync` after `icbi` before `isync` so
    // broadcast I-cache invalidations complete across all SMP cores/SMT threads before any
    // subsequent atomic store publishes the entry pointer, followed by `isync` to discard
    // prefetched instructions on the local thread.
    unsafe {
        asm!("sync", options(nostack, preserves_flags));
        asm!("isync", options(nostack, preserves_flags));
    }
}

/// Captures the current module's TOC pointer (`r2`) for `ELFv1` 24-byte OPD descriptors.
#[cfg(all(
    target_os = "linux",
    target_arch = "powerpc64",
    target_endian = "big",
    not(target_abi = "elfv2")
))]
#[inline]
fn current_toc_r2() -> u64 {
    let toc: u64;
    // SAFETY: reading GPR `r2` (the ABI TOC pointer on ELFv1) has no side effects.
    unsafe {
        std::arch::asm!("mr {}, 2", out(reg) toc, options(nomem, nostack, preserves_flags));
    }
    toc
}

/// Flushes data and/or instruction caches on Linux MIPS (including `PlayStation` 2 R5900) via
/// `SYS_cacheflush(addr, len, flags)`.
#[cfg(all(target_os = "linux", target_arch = "mips", target_endian = "little"))]
unsafe fn flush_mips_cache(ptr: *const u8, len: usize, cache: libc::c_int) {
    if len == 0 {
        return;
    }
    // SAFETY: `SYS_cacheflush` is the standard Linux MIPS cache-coherency syscall on mapped memory.
    let _ = unsafe {
        libc::syscall(
            libc::SYS_cacheflush,
            ptr.cast::<libc::c_void>(),
            libc::c_int::try_from(len).unwrap_or(libc::c_int::MAX),
            cache,
        )
    };
}

/// Flushes both data and instruction caches (`BCACHE`) on Linux MIPS.
#[cfg(all(target_os = "linux", target_arch = "mips", target_endian = "little"))]
unsafe fn flush_mips_icache(ptr: *const u8, len: usize) {
    const BCACHE: libc::c_int = 3;
    // SAFETY: caller guarantees `[ptr, ptr + len)` is a mapped region.
    unsafe {
        flush_mips_cache(ptr, len, BCACHE);
    }
}

/// Writes back dirty data-cache lines (`DCACHE`) on Linux MIPS (used on the RW alias before
/// invalidating the distinct RX alias on VIPT/write-back caches such as R5900).
#[cfg(all(target_os = "linux", target_arch = "mips", target_endian = "little"))]
unsafe fn flush_mips_dcache(ptr: *const u8, len: usize) {
    const DCACHE: libc::c_int = 2;
    // SAFETY: caller guarantees `[ptr, ptr + len)` is a mapped region.
    unsafe {
        flush_mips_cache(ptr, len, DCACHE);
    }
}

/// Returns the runtime OS page size (4 KiB or 64 KiB on Linux PPC64/PS3 kernels).
#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "powerpc64", target_endian = "big"),
        all(target_arch = "mips", target_endian = "little")
    )
))]
fn linux_page_size() -> usize {
    // SAFETY: `sysconf(_SC_PAGESIZE)` is a read-only POSIX query.
    let raw = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    usize::try_from(raw)
        .unwrap_or(4096)
        .max(4096)
        .next_power_of_two()
}

/// Shared [`JITModule`] arena owned jointly by [`FastCompiler`](super::FastCompiler) and all
/// Dense W^X dual-mapped executable code chunk on Linux (`memfd_create` mapped once `RW` and once
/// `RX`). Eliminates per-function page rounding waste and per-function `mprotect` TLB
/// shootdowns while preserving strict W^X (no virtual page is ever simultaneously writable and
/// executable).
#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "powerpc64", target_endian = "big"),
        all(target_arch = "mips", target_endian = "little")
    )
))]
struct DualMapChunk {
    rw_base: *mut u8,
    rx_base: *const u8,
    capacity: usize,
    cursor: usize,
}

#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "powerpc64", target_endian = "big"),
        all(target_arch = "mips", target_endian = "little")
    )
))]
// SAFETY: `DualMapChunk` owns exclusive `mmap` regions synchronized by `SharedJitArena::state`.
unsafe impl Send for DualMapChunk {}

#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "powerpc64", target_endian = "big"),
        all(target_arch = "mips", target_endian = "little")
    )
))]
impl DualMapChunk {
    fn new(capacity: usize, helper_slots: &[usize]) -> io::Result<Self> {
        let page_size = linux_page_size();
        let page_mask = page_size - 1;
        let cap = (capacity.max(page_size) + page_mask) & !page_mask;
        // Invoke `SYS_memfd_create` directly so binaries link cleanly against older glibc sysroots
        // that predate the glibc `memfd_create` wrapper symbol.
        // SAFETY: valid NUL-terminated name and flags for `SYS_memfd_create`.
        let raw_fd = unsafe {
            libc::syscall(
                libc::SYS_memfd_create,
                c"ristretto-jit".as_ptr(),
                libc::MFD_CLOEXEC,
            )
        };
        let fd = libc::c_int::try_from(raw_fd).unwrap_or(-1);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let cap_off =
            libc::off_t::try_from(cap).map_err(|_| io::Error::other("chunk size overflow"))?;
        // SAFETY: `fd` is a valid anonymous memfd owned by this scope.
        let trunc_rc = unsafe { libc::ftruncate(fd, cap_off) };
        if trunc_rc != 0 {
            let err = io::Error::last_os_error();
            // SAFETY: closing owned `fd`.
            unsafe {
                libc::close(fd);
            }
            return Err(err);
        }
        // SAFETY: creating disjoint `RW` and `RX` aliases backed by `fd` (strict W^X).
        let rw = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                cap,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if rw == libc::MAP_FAILED || rw.is_null() {
            let err = io::Error::last_os_error();
            // SAFETY: closing owned `fd`.
            unsafe {
                libc::close(fd);
            }
            return Err(err);
        }
        // SAFETY: creating read+execute alias backed by `fd`.
        let rx = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                cap,
                libc::PROT_READ | libc::PROT_EXEC,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        // SAFETY: kernel retains the shmem object via the active mappings; close `fd` immediately.
        unsafe {
            libc::close(fd);
        }
        if rx == libc::MAP_FAILED || rx.is_null() {
            let err = io::Error::last_os_error();
            // SAFETY: `rw` was successfully mapped with size `cap`.
            unsafe {
                libc::munmap(rw, cap);
            }
            return Err(err);
        }
        let chunk = Self {
            rw_base: rw.cast::<u8>(),
            rx_base: rx.cast::<u8>(),
            capacity: cap,
            cursor: 0,
        };
        #[cfg(target_arch = "x86_64")]
        let chunk = {
            let mut chunk = chunk;
            chunk.init_x86_64_trampoline_table(helper_slots);
            chunk
        };
        #[cfg(not(target_arch = "x86_64"))]
        let _ = helper_slots;
        Ok(chunk)
    }

    /// Writes a 16-byte shared PLT+GOT slot per runtime helper at the start of this chunk:
    /// `[0xff, 0x25, 0x02, 0x00, 0x00, 0x00, 0x90, 0x90, <u64 helper_addr>]`
    /// (`jmp qword ptr [rip + 2]; nop; nop; dq helper_addr`).
    /// Every function in this chunk shares these entries for `X86CallPLTRel4`, external
    /// `X86CallPCRel4`, and `X86GOTPCRel4` relocations.
    #[cfg(target_arch = "x86_64")]
    fn init_x86_64_trampoline_table(&mut self, helper_slots: &[usize]) {
        const ENTRY_BYTES: usize = 16;
        let table_bytes = helper_slots.len().saturating_mul(ENTRY_BYTES);
        if table_bytes > self.capacity {
            return;
        }
        for (slot, &addr) in helper_slots.iter().enumerate() {
            let base = slot * ENTRY_BYTES;
            // SAFETY: `base + 16 <= table_bytes <= self.capacity` inside `rw_base`.
            unsafe {
                let dst = self.rw_base.add(base);
                std::ptr::copy_nonoverlapping(
                    [0xffu8, 0x25, 0x02, 0x00, 0x00, 0x00, 0x90, 0x90].as_ptr(),
                    dst,
                    8,
                );
                std::ptr::write_unaligned(dst.add(8).cast::<u64>(), addr as u64);
            }
        }
        self.cursor = table_bytes;
    }

    fn try_alloc(&mut self, len: usize, align: usize) -> Option<(usize, *mut u8, *const u8)> {
        let align = align.max(16).next_power_of_two();
        let mask = align - 1;
        let aligned = self.cursor.checked_add(mask)? & !mask;
        let end = aligned.checked_add(len)?;
        if end > self.capacity {
            return None;
        }
        self.cursor = end;
        // SAFETY: `aligned..end` lies strictly inside `[0, self.capacity)` of both mappings.
        unsafe {
            Some((
                aligned,
                self.rw_base.add(aligned),
                self.rx_base.add(aligned),
            ))
        }
    }
}

#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "powerpc64", target_endian = "big"),
        all(target_arch = "mips", target_endian = "little")
    )
))]
impl Drop for DualMapChunk {
    fn drop(&mut self) {
        // SAFETY: `SharedJitArena::drop` guarantees no executing code references these mappings.
        unsafe {
            libc::munmap(self.rx_base.cast_mut().cast(), self.capacity);
            libc::munmap(self.rw_base.cast(), self.capacity);
        }
    }
}

#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "powerpc64", target_endian = "big"),
        all(target_arch = "mips", target_endian = "little")
    )
))]
struct DualMapArena {
    chunks: Vec<DualMapChunk>,
    next_chunk_size: usize,
    disabled: bool,
    live_chunks: Arc<AtomicUsize>,
    allocated_chunks: Arc<AtomicUsize>,
}

#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "powerpc64", target_endian = "big"),
        all(target_arch = "mips", target_endian = "little")
    )
))]
impl DualMapArena {
    fn new(live_chunks: Arc<AtomicUsize>, allocated_chunks: Arc<AtomicUsize>) -> Self {
        Self {
            chunks: Vec::new(),
            next_chunk_size: INITIAL_CHUNK_BYTES,
            disabled: false,
            live_chunks,
            allocated_chunks,
        }
    }

    fn alloc(
        &mut self,
        len: usize,
        align: usize,
        helper_slots: &[usize],
    ) -> Option<(usize, *mut u8, *const u8)> {
        if self.disabled {
            return None;
        }
        if let Some(last) = self.chunks.last_mut()
            && let Some(ptrs) = last.try_alloc(len, align)
        {
            return Some(ptrs);
        }
        let header_bytes = helper_slots.len().saturating_mul(16);
        let reserve = self.next_chunk_size.max(
            header_bytes
                .saturating_add(len)
                .saturating_add(align.max(16)),
        );
        if let Ok(mut chunk) = DualMapChunk::new(reserve, helper_slots) {
            self.next_chunk_size = self.next_chunk_size.saturating_mul(2).min(MAX_CHUNK_BYTES);
            self.live_chunks.fetch_add(1, Ordering::Relaxed);
            self.allocated_chunks.fetch_add(1, Ordering::Relaxed);
            let ptrs = chunk.try_alloc(len, align);
            self.chunks.push(chunk);
            ptrs
        } else {
            self.disabled = true;
            None
        }
    }

    fn free_all(&mut self) {
        let count = self.chunks.len();
        self.chunks.clear();
        if count > 0 {
            self.live_chunks.fetch_sub(count, Ordering::Relaxed);
        }
    }
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
struct ArenaPublishState {
    module: Option<JITModule>,
    dual_map: DualMapArena,
}

#[cfg(all(
    not(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux")
    )),
    not(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))
))]
struct ArenaPublishState {
    module: Option<JITModule>,
}

/// [`FastFunction`](super::abi::FastFunction)s published into it.
#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
pub(crate) struct SharedJitArena {
    helper_symbols: Vec<(String, usize)>,
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    helper_addrs: ahash::AHashMap<u32, (usize, usize)>,
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    helper_slot_addrs: Vec<usize>,
    helper_decls: HelperDecls,
    state: Mutex<ArenaPublishState>,
    stats: Arc<ArenaStats>,
}

#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
impl Debug for SharedJitArena {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedJitArena")
            .field("helper_count", &self.helper_symbols.len())
            .finish_non_exhaustive()
    }
}

#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
impl SharedJitArena {
    pub(crate) fn new(
        target_isa: &OwnedTargetIsa,
        helper_symbols: &[(&str, *const u8)],
        stats: Arc<ArenaStats>,
    ) -> Result<Self> {
        let mut jit_builder = JITBuilder::with_isa(Arc::clone(target_isa), default_libcall_names());
        jit_builder.symbol(symbols::FREM, jit_frem as *const u8);
        jit_builder.symbol(symbols::DREM, jit_drem as *const u8);
        jit_builder.symbol(symbols::SIN, jit_sin as *const u8);
        jit_builder.symbol(symbols::COS, jit_cos as *const u8);
        let mut snapshot = Vec::with_capacity(helper_symbols.len());
        #[cfg(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        let mut name_to_addr: ahash::AHashMap<&str, usize> = ahash::AHashMap::from([
            (symbols::FREM, jit_frem as *const () as usize),
            (symbols::DREM, jit_drem as *const () as usize),
            (symbols::SIN, jit_sin as *const () as usize),
            (symbols::COS, jit_cos as *const () as usize),
        ]);
        for &(name, ptr) in helper_symbols {
            jit_builder.symbol(name, ptr);
            snapshot.push((name.to_owned(), ptr as usize));
            #[cfg(all(
                target_os = "linux",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ))]
            {
                name_to_addr.insert(name, ptr as usize);
            }
        }
        jit_builder.memory_provider(Box::new(ChunkedArenaProvider::new(
            Arc::clone(&stats.live_chunks),
            Arc::clone(&stats.allocated_chunks),
        )));
        let mut jit_module = JITModule::new(jit_builder);
        #[cfg(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        let mut helper_addrs: ahash::AHashMap<u32, (usize, usize)> = ahash::AHashMap::new();
        #[cfg(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        let mut helper_slot_addrs: Vec<usize> = Vec::new();
        let helper_decls =
            HelperDecls::build(CompileTarget::Native(target_isa.as_ref()), |name, sig| {
                let id = jit_module
                    .declare_function(name, Linkage::Import, &sig)
                    .map(cranelift::module::FuncId::as_u32)
                    .map_err(|e| InternalError(format!("Failed to declare {name}: {e}")))?;
                #[cfg(all(
                    target_os = "linux",
                    any(target_arch = "x86_64", target_arch = "aarch64")
                ))]
                if let Some(&addr) = name_to_addr.get(name) {
                    let slot = helper_slot_addrs.len();
                    helper_slot_addrs.push(addr);
                    helper_addrs.insert(id, (slot, addr));
                }
                Ok(id)
            })?;
        stats.module_count.fetch_add(1, Ordering::Relaxed);
        Ok(Self {
            helper_symbols: snapshot,
            #[cfg(all(
                target_os = "linux",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ))]
            helper_addrs,
            #[cfg(all(
                target_os = "linux",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ))]
            helper_slot_addrs,
            helper_decls,
            state: Mutex::new(ArenaPublishState {
                module: Some(jit_module),
                #[cfg(all(
                    target_os = "linux",
                    any(target_arch = "x86_64", target_arch = "aarch64")
                ))]
                dual_map: DualMapArena::new(
                    Arc::clone(&stats.live_chunks),
                    Arc::clone(&stats.allocated_chunks),
                ),
            }),
            stats,
        })
    }

    pub(crate) fn matches_symbols(&self, helper_symbols: &[(&str, *const u8)]) -> bool {
        if self.helper_symbols.len() != helper_symbols.len() {
            return false;
        }
        self.helper_symbols.iter().zip(helper_symbols.iter()).all(
            |((stored_name, stored_ptr), &(name, ptr))| {
                stored_name == name && *stored_ptr == ptr as usize
            },
        )
    }

    pub(crate) const fn helper_decls(&self) -> &HelperDecls {
        &self.helper_decls
    }

    /// Attempts to publish `code_bytes` densely into the Linux dual-mapped `RW`/`RX` arena with
    /// zero `mprotect` syscalls and 16-byte packing. Returns `None` (falling back cleanly to
    /// `JITModule`) if any relocation uses an unsupported target or kind, or if `memfd_create`
    /// is unavailable in the host environment.
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    #[expect(
        clippy::too_many_lines,
        reason = "pre-validates and patches all supported x86_64/aarch64 relocations into dual-mapped RW/RX chunks atomically"
    )]
    fn try_publish_dual_map(
        &self,
        dual_map: &mut DualMapArena,
        func: &Function,
        alignment: u64,
        code_bytes: &[u8],
        mach_relocs: &[MachReloc],
    ) -> Option<*const u8> {
        // Pre-validate every relocation before reserving space in the chunk so a fallback leaves
        // zero wasted bytes behind.
        enum ResolvedReloc {
            Abs8 {
                offset: usize,
                value: u64,
            },
            PcRel4Self {
                offset: usize,
                delta: i32,
            },
            #[cfg(target_arch = "x86_64")]
            ChunkPcRel4 {
                offset: usize,
                target_chunk_offset: i64,
                addend: i64,
            },
        }
        let mut resolved = Vec::with_capacity(mach_relocs.len());
        for reloc in mach_relocs {
            let offset = usize::try_from(reloc.offset).ok()?;
            let codegen::RelocTarget::ExternalName(ExternalName::User(user_ref)) = reloc.target
            else {
                return None;
            };
            let ext = &func.params.user_named_funcs()[user_ref];
            let is_self = ext.namespace == SELF_CALL_NAMESPACE && ext.index == 0;
            match reloc.kind {
                Reloc::Abs8 => {
                    if is_self || ext.namespace != 0 || offset.checked_add(8)? > code_bytes.len() {
                        return None;
                    }
                    let &(_, target) = self.helper_addrs.get(&ext.index)?;
                    let value = (target as u64).wrapping_add_signed(reloc.addend);
                    resolved.push(ResolvedReloc::Abs8 { offset, value });
                }
                Reloc::X86PCRel4 => {
                    if !is_self || offset.checked_add(4)? > code_bytes.len() {
                        return None;
                    }
                    let delta = reloc.addend.checked_sub(i64::from(reloc.offset))?;
                    let delta = i32::try_from(delta).ok()?;
                    resolved.push(ResolvedReloc::PcRel4Self { offset, delta });
                }
                Reloc::X86CallPCRel4 | Reloc::X86CallPLTRel4 => {
                    if offset.checked_add(4)? > code_bytes.len() {
                        return None;
                    }
                    if is_self {
                        let delta = reloc.addend.checked_sub(i64::from(reloc.offset))?;
                        let delta = i32::try_from(delta).ok()?;
                        resolved.push(ResolvedReloc::PcRel4Self { offset, delta });
                    } else {
                        #[cfg(target_arch = "x86_64")]
                        {
                            if ext.namespace != 0 {
                                return None;
                            }
                            let &(slot, _) = self.helper_addrs.get(&ext.index)?;
                            let target_chunk_offset = i64::try_from(slot.checked_mul(16)?).ok()?;
                            resolved.push(ResolvedReloc::ChunkPcRel4 {
                                offset,
                                target_chunk_offset,
                                addend: reloc.addend,
                            });
                        }
                        #[cfg(not(target_arch = "x86_64"))]
                        return None;
                    }
                }
                #[cfg(target_arch = "x86_64")]
                Reloc::X86GOTPCRel4 => {
                    if is_self || ext.namespace != 0 || offset.checked_add(4)? > code_bytes.len() {
                        return None;
                    }
                    let &(slot, _) = self.helper_addrs.get(&ext.index)?;
                    let target_chunk_offset =
                        i64::try_from(slot.checked_mul(16)?.checked_add(8)?).ok()?;
                    resolved.push(ResolvedReloc::ChunkPcRel4 {
                        offset,
                        target_chunk_offset,
                        addend: reloc.addend,
                    });
                }
                _ => return None,
            }
        }
        let align = usize::try_from(alignment).unwrap_or(16).max(16);
        let (chunk_offset, write_ptr, exec_ptr) =
            dual_map.alloc(code_bytes.len(), align, &self.helper_slot_addrs)?;
        #[cfg(target_arch = "x86_64")]
        let chunk_offset_i64 = i64::try_from(chunk_offset).ok()?;
        #[cfg(not(target_arch = "x86_64"))]
        let _ = chunk_offset;
        // SAFETY: `write_ptr` points to a fresh exclusively-owned writable region of `code_bytes.len()`
        // bytes inside our `memfd_create` RW alias.
        unsafe {
            std::ptr::copy_nonoverlapping(code_bytes.as_ptr(), write_ptr, code_bytes.len());
            for item in resolved {
                match item {
                    ResolvedReloc::Abs8 { offset, value } => {
                        std::ptr::write_unaligned(write_ptr.add(offset).cast::<u64>(), value);
                    }
                    ResolvedReloc::PcRel4Self { offset, delta } => {
                        std::ptr::write_unaligned(write_ptr.add(offset).cast::<i32>(), delta);
                    }
                    #[cfg(target_arch = "x86_64")]
                    ResolvedReloc::ChunkPcRel4 {
                        offset,
                        target_chunk_offset,
                        addend,
                    } => {
                        let at_chunk_offset = chunk_offset_i64 + i64::try_from(offset).ok()?;
                        let delta =
                            i32::try_from(target_chunk_offset - at_chunk_offset + addend).ok()?;
                        std::ptr::write_unaligned(write_ptr.add(offset).cast::<i32>(), delta);
                    }
                }
            }
        }
        // Ensure all instruction bytes and patched relocations are visible before publishing `exec_ptr`.
        std::sync::atomic::fence(Ordering::Release);
        #[cfg(target_arch = "aarch64")]
        // SAFETY: flush data cache and invalidate instruction cache for `exec_ptr..exec_ptr + len` on ARM64
        // without relying on libgcc's `__clear_cache` symbol (absent in static musl toolchains).
        unsafe {
            flush_aarch64_icache(exec_ptr, code_bytes.len());
        }
        Some(exec_ptr)
    }

    /// Publishes already-compiled machine code bytes into the shared [`JITModule`], applies
    /// relocations, flips only the newly allocated pages to `RX`, and returns the callable
    /// function entry pointer.
    pub(crate) fn publish_compiled_function(
        &self,
        signature: &Signature,
        func: &Function,
        alignment: u64,
        code_bytes: &[u8],
        mach_relocs: &[MachReloc],
    ) -> Result<*const u8> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        #[cfg(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        if let Some(code) = self.try_publish_dual_map(
            &mut guard.dual_map,
            func,
            alignment,
            code_bytes,
            mach_relocs,
        ) {
            self.stats
                .compiled_functions
                .fetch_add(1, Ordering::Relaxed);
            return Ok(code);
        }
        let Some(jit_module) = guard.module.as_mut() else {
            return Err(InternalError("shared JIT arena already freed".to_owned()));
        };
        let func_id = jit_module.declare_anonymous_function(signature)?;
        let relocs: Vec<ModuleReloc> = mach_relocs
            .iter()
            .map(|reloc| {
                let mut mr = ModuleReloc::from_mach_reloc(reloc, func, func_id);
                if matches!(
                    mr.name,
                    ModuleRelocTarget::User {
                        namespace: SELF_CALL_NAMESPACE,
                        index: 0,
                    }
                ) {
                    mr.name = ModuleRelocTarget::FunctionOffset(func_id, 0);
                }
                mr
            })
            .collect();
        jit_module.define_function_bytes(func_id, alignment, code_bytes, &relocs)?;
        jit_module.finalize_definitions()?;
        let code = jit_module.get_finalized_function(func_id);
        self.stats
            .compiled_functions
            .fetch_add(1, Ordering::Relaxed);
        Ok(code)
    }
}

#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
impl Drop for SharedJitArena {
    fn drop(&mut self) {
        let state = match self.state.get_mut() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        #[cfg(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        state.dual_map.free_all();
        if let Some(module) = state.module.take() {
            // SAFETY: this `Arc<SharedJitArena>` is the final owner of every `FastFunction` and
            // `FastCompiler` referencing this module's executable memory.
            unsafe {
                module.free_memory();
            }
        }
    }
}

/// Fallback W^X `mmap`/`mprotect` chunk on Linux kernels lacking `SYS_memfd_create`.
#[cfg(any(
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
))]
struct MprotectChunk {
    ptr: *mut u8,
    len: usize,
}

#[cfg(any(
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
))]
// SAFETY: `MprotectChunk` owns an exclusive anonymous `mmap` synchronized by `SharedJitArena::state`.
unsafe impl Send for MprotectChunk {}

#[cfg(any(
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
))]
impl Drop for MprotectChunk {
    fn drop(&mut self) {
        // SAFETY: `SharedJitArena::drop` guarantees no executing code references this mapping.
        unsafe {
            libc::munmap(self.ptr.cast(), self.len);
        }
    }
}

#[cfg(any(
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
))]
struct CustomArenaState {
    dual_map: DualMapArena,
    fallback_chunks: Vec<MprotectChunk>,
}

/// Executable W^X code arena for the `PowerPC64` big-endian JIT backend (`ELFv1` OPD + `ELFv2` direct).
#[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
pub(crate) struct SharedJitArena {
    helper_symbols: Vec<(String, usize)>,
    helper_addrs: Vec<usize>,
    helper_decls: HelperDecls,
    state: Mutex<CustomArenaState>,
    stats: Arc<ArenaStats>,
}

#[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
impl Debug for SharedJitArena {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedJitArena")
            .field("target", &"powerpc64-be")
            .field("helper_count", &self.helper_symbols.len())
            .finish_non_exhaustive()
    }
}

#[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
impl SharedJitArena {
    pub(crate) fn new_ppc64(
        target: &Ppc64BeTarget,
        helper_symbols: &[(&str, *const u8)],
        stats: Arc<ArenaStats>,
    ) -> Result<Self> {
        let mut snapshot = Vec::with_capacity(helper_symbols.len());
        let mut name_to_addr: ahash::AHashMap<&str, usize> = ahash::AHashMap::from([
            (symbols::FREM, jit_frem as *const () as usize),
            (symbols::DREM, jit_drem as *const () as usize),
            (symbols::SIN, jit_sin as *const () as usize),
            (symbols::COS, jit_cos as *const () as usize),
        ]);
        for &(name, ptr) in helper_symbols {
            snapshot.push((name.to_owned(), ptr as usize));
            name_to_addr.insert(name, ptr as usize);
        }
        let helper_decls = HelperDecls::for_target(CompileTarget::Ppc64Be(target))?;
        let mut helper_addrs = Vec::new();
        for idx in 0u32.. {
            let Some(sym_name) = helper_decls.symbol_name(idx) else {
                break;
            };
            helper_addrs.push(name_to_addr.get(sym_name).copied().unwrap_or(0));
        }
        stats.module_count.fetch_add(1, Ordering::Relaxed);
        Ok(Self {
            helper_symbols: snapshot,
            helper_addrs,
            helper_decls,
            state: Mutex::new(CustomArenaState {
                dual_map: DualMapArena::new(
                    Arc::clone(&stats.live_chunks),
                    Arc::clone(&stats.allocated_chunks),
                ),
                fallback_chunks: Vec::new(),
            }),
            stats,
        })
    }

    pub(crate) fn matches_symbols(&self, helper_symbols: &[(&str, *const u8)]) -> bool {
        if self.helper_symbols.len() != helper_symbols.len() {
            return false;
        }
        self.helper_symbols.iter().zip(helper_symbols.iter()).all(
            |((stored_name, stored_ptr), &(name, ptr))| {
                stored_name == name && *stored_ptr == ptr as usize
            },
        )
    }

    pub(crate) const fn helper_decls(&self) -> &HelperDecls {
        &self.helper_decls
    }

    /// Patches relocations, publishes `compiled` into W^X executable memory, flushes `PowerPC`
    /// caches (`dcbst`/`sync`/`icbi`/`isync`), and returns the callable entry pointer (an `ELFv1`
    /// 24-byte OPD descriptor pointer on `target_abi = "elfv1"`, or the direct code entry pointer
    /// on `target_abi = "elfv2"`).
    #[expect(
        clippy::too_many_lines,
        reason = "relocation patching, dual-map publish, mprotect fallback, OPD setup, and icache flush"
    )]
    pub(crate) fn publish_ppc64_function(&self, compiled: &CompiledPpc64Code) -> Result<*const u8> {
        let mut patched = compiled.code.clone();
        for reloc in &compiled.relocs {
            match reloc.kind {
                Ppc64RelocKind::HelperAddr64 { index } => {
                    let addr = usize::try_from(index)
                        .ok()
                        .and_then(|i| self.helper_addrs.get(i).copied())
                        .unwrap_or(0);
                    if addr == 0 {
                        let sym = self.helper_decls.symbol_name(index).unwrap_or("<unknown>");
                        return Err(InternalError(format!(
                            "missing PPC64 JIT helper symbol '{sym}' (index {index})"
                        )));
                    }
                    if reloc.offset.saturating_add(20) > patched.len() {
                        return Err(InternalError(format!(
                            "PPC64 HelperAddr64 relocation out of bounds at offset {}",
                            reloc.offset
                        )));
                    }
                    CodeSink::patch_imm64_at(&mut patched, reloc.offset, Gpr::R12, addr as u64);
                }
                Ppc64RelocKind::SelfCallRel24 => {
                    // `emit.rs` already encoded `bl -(reloc.offset)` targeting offset 0 of this
                    // function; validate range strictly before publishing.
                    if reloc.offset >= compiled.code_len || reloc.offset >= (1 << 25) {
                        return Err(InternalError(format!(
                            "PPC64 SelfCallRel24 relocation out of range at offset {}",
                            reloc.offset
                        )));
                    }
                }
            }
        }

        #[cfg(not(target_abi = "elfv2"))]
        let opd_off = (patched.len() + 7) & !7;
        #[cfg(not(target_abi = "elfv2"))]
        let total_len = opd_off + 24;
        #[cfg(target_abi = "elfv2")]
        let total_len = patched.len();

        let align = usize::try_from(compiled.alignment).unwrap_or(16).max(16);
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let entry_ptr = if let Some((_, write_ptr, exec_ptr)) =
            guard.dual_map.alloc(total_len, align, &[])
        {
            // SAFETY: `write_ptr` points to a fresh exclusively-owned writable region of
            // `total_len` bytes inside our `memfd_create` RW alias.
            unsafe {
                std::ptr::copy_nonoverlapping(patched.as_ptr(), write_ptr, patched.len());
                #[cfg(not(target_abi = "elfv2"))]
                let entry = {
                    let mut opd_bytes = [0u8; 24];
                    opd_bytes[0..8].copy_from_slice(&(exec_ptr.addr() as u64).to_ne_bytes());
                    opd_bytes[8..16].copy_from_slice(&current_toc_r2().to_ne_bytes());
                    std::ptr::copy_nonoverlapping(opd_bytes.as_ptr(), write_ptr.add(opd_off), 24);
                    exec_ptr.add(opd_off)
                };
                #[cfg(target_abi = "elfv2")]
                let entry = exec_ptr;
                std::sync::atomic::fence(Ordering::Release);
                flush_ppc64_icache(write_ptr, exec_ptr, compiled.code_len);
                entry
            }
        } else {
            // Kernel lacks `SYS_memfd_create` (e.g. legacy PS3 Linux < 3.17): allocate an
            // anonymous page-aligned RW mapping, populate code + OPD, flip RW -> RX, and flush.
            let page_size = linux_page_size();
            let page_mask = page_size - 1;
            let map_len = (total_len.max(page_size) + page_mask) & !page_mask;
            // SAFETY: anonymous private RW mapping for W^X JIT code publication.
            let raw = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    map_len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                    -1,
                    0,
                )
            };
            if raw == libc::MAP_FAILED || raw.is_null() {
                return Err(InternalError(format!(
                    "PPC64 JIT mmap fallback failed: {}",
                    io::Error::last_os_error()
                )));
            }
            let ptr = raw.cast::<u8>();
            // SAFETY: `ptr` owns `map_len >= total_len` writable bytes.
            let entry = unsafe {
                std::ptr::copy_nonoverlapping(patched.as_ptr(), ptr, patched.len());
                #[cfg(not(target_abi = "elfv2"))]
                let entry = {
                    let mut opd_bytes = [0u8; 24];
                    opd_bytes[0..8].copy_from_slice(&(ptr.addr() as u64).to_ne_bytes());
                    opd_bytes[8..16].copy_from_slice(&current_toc_r2().to_ne_bytes());
                    std::ptr::copy_nonoverlapping(opd_bytes.as_ptr(), ptr.add(opd_off), 24);
                    ptr.add(opd_off).cast_const()
                };
                #[cfg(target_abi = "elfv2")]
                let entry = ptr.cast_const();
                if libc::mprotect(raw, map_len, libc::PROT_READ | libc::PROT_EXEC) != 0 {
                    let err = io::Error::last_os_error();
                    libc::munmap(raw, map_len);
                    return Err(InternalError(format!(
                        "PPC64 JIT mprotect(RX) failed: {err}"
                    )));
                }
                std::sync::atomic::fence(Ordering::Release);
                flush_ppc64_icache(ptr, ptr, compiled.code_len);
                entry
            };
            guard
                .fallback_chunks
                .push(MprotectChunk { ptr, len: map_len });
            self.stats.live_chunks.fetch_add(1, Ordering::Relaxed);
            self.stats.allocated_chunks.fetch_add(1, Ordering::Relaxed);
            entry
        };

        self.stats
            .compiled_functions
            .fetch_add(1, Ordering::Relaxed);
        Ok(entry_ptr)
    }
}

#[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
impl Drop for SharedJitArena {
    fn drop(&mut self) {
        let state = match self.state.get_mut() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        state.dual_map.free_all();
        let fallback_count = state.fallback_chunks.len();
        state.fallback_chunks.clear();
        if fallback_count > 0 {
            self.stats
                .live_chunks
                .fetch_sub(fallback_count, Ordering::Relaxed);
        }
    }
}

/// Executable W^X code arena for the MIPS32 O32 LE (`PlayStation` 2 R5900) JIT backend.
#[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
pub(crate) struct SharedJitArena {
    helper_symbols: Vec<(String, usize)>,
    helper_addrs: Vec<usize>,
    helper_decls: HelperDecls,
    state: Mutex<CustomArenaState>,
    stats: Arc<ArenaStats>,
}

#[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
impl Debug for SharedJitArena {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedJitArena")
            .field("target", &"mips32-le-r5900")
            .field("helper_count", &self.helper_symbols.len())
            .finish_non_exhaustive()
    }
}

#[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
impl SharedJitArena {
    pub(crate) fn new_mips(
        target: &Mips32Target,
        helper_symbols: &[(&str, *const u8)],
        stats: Arc<ArenaStats>,
    ) -> Result<Self> {
        let mut snapshot = Vec::with_capacity(helper_symbols.len());
        let mut name_to_addr: ahash::AHashMap<&str, usize> =
            ahash::AHashMap::with_capacity(helper_symbols.len() + 4);
        for &(name, ptr) in helper_symbols {
            snapshot.push((name.to_owned(), ptr as usize));
            name_to_addr.insert(name, ptr as usize);
        }
        // Always bind raw integer-bit (`u32`/`u64`) O32 wrappers for `frem`/`drem`/`sin`/`cos`
        // after caller `helper_symbols` so our soft-float GPR calling convention is enforced on
        // both soft-float `musl` and hard-float `gnu`.
        name_to_addr.insert(symbols::FREM, mips_frem as *const () as usize);
        name_to_addr.insert(symbols::DREM, mips_drem as *const () as usize);
        name_to_addr.insert(symbols::SIN, mips_sin as *const () as usize);
        name_to_addr.insert(symbols::COS, mips_cos as *const () as usize);
        let helper_decls = HelperDecls::for_target(CompileTarget::Mips32Le(target))?;
        let mut helper_addrs = Vec::new();
        for idx in 0u32.. {
            let Some(sym_name) = helper_decls.symbol_name(idx) else {
                break;
            };
            helper_addrs.push(name_to_addr.get(sym_name).copied().unwrap_or(0));
        }
        stats.module_count.fetch_add(1, Ordering::Relaxed);
        Ok(Self {
            helper_symbols: snapshot,
            helper_addrs,
            helper_decls,
            state: Mutex::new(CustomArenaState {
                dual_map: DualMapArena::new(
                    Arc::clone(&stats.live_chunks),
                    Arc::clone(&stats.allocated_chunks),
                ),
                fallback_chunks: Vec::new(),
            }),
            stats,
        })
    }

    pub(crate) fn matches_symbols(&self, helper_symbols: &[(&str, *const u8)]) -> bool {
        if self.helper_symbols.len() != helper_symbols.len() {
            return false;
        }
        self.helper_symbols.iter().zip(helper_symbols.iter()).all(
            |((stored_name, stored_ptr), &(name, ptr))| {
                stored_name == name && *stored_ptr == ptr as usize
            },
        )
    }

    pub(crate) const fn helper_decls(&self) -> &HelperDecls {
        &self.helper_decls
    }

    /// Patches relocations, publishes `compiled` into W^X executable memory, flushes MIPS
    /// caches via `SYS_cacheflush`, and returns the callable O32 entry pointer.
    #[expect(
        clippy::too_many_lines,
        reason = "relocation patching, dual-map publish, mprotect fallback, and cacheflush"
    )]
    pub(crate) fn publish_mips_function(&self, compiled: &CompiledMipsCode) -> Result<*const u8> {
        let mut patched = compiled.code.clone();
        let mut self_relocs = Vec::new();
        for reloc in &compiled.relocs {
            if reloc.offset.saturating_add(8) > patched.len() {
                return Err(InternalError(format!(
                    "MIPS32 relocation out of bounds at offset {}",
                    reloc.offset
                )));
            }
            match reloc.kind {
                MipsRelocKind::HelperAddr32 { index } => {
                    let addr = usize::try_from(index)
                        .ok()
                        .and_then(|i| self.helper_addrs.get(i).copied())
                        .unwrap_or(0);
                    if addr == 0 {
                        let sym = self.helper_decls.symbol_name(index).unwrap_or("<unknown>");
                        return Err(InternalError(format!(
                            "missing MIPS32 JIT helper symbol '{sym}' (index {index})"
                        )));
                    }
                    MipsCodeSink::patch_imm32_at(
                        &mut patched,
                        reloc.offset,
                        MipsGpr::T9,
                        u32::try_from(addr)?,
                    );
                }
                MipsRelocKind::BuiltinAddr32 { builtin } => {
                    MipsCodeSink::patch_imm32_at(
                        &mut patched,
                        reloc.offset,
                        MipsGpr::T9,
                        u32::try_from(builtin.addr())?,
                    );
                }
                MipsRelocKind::SelfAddr32 => {
                    self_relocs.push(reloc.offset);
                }
            }
        }

        let total_len = patched.len();
        let align = usize::try_from(compiled.alignment).unwrap_or(16).max(16);
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let entry_ptr =
            if let Some((_, write_ptr, exec_ptr)) = guard.dual_map.alloc(total_len, align, &[]) {
                let exec_addr = u32::try_from(exec_ptr.addr())?;
                for off in &self_relocs {
                    MipsCodeSink::patch_imm32_at(&mut patched, *off, MipsGpr::T9, exec_addr);
                }
                // SAFETY: `write_ptr` points to a fresh exclusively-owned writable region of
                // `total_len` bytes inside our `memfd_create` RW alias; flush D-cache on `write_ptr`
                // (covering both machine code and trailing jump tables) before invalidating `exec_ptr`.
                unsafe {
                    std::ptr::copy_nonoverlapping(patched.as_ptr(), write_ptr, total_len);
                    std::sync::atomic::fence(Ordering::Release);
                    flush_mips_dcache(write_ptr.cast_const(), total_len);
                    flush_mips_icache(exec_ptr, total_len);
                }
                exec_ptr
            } else {
                let page_size = linux_page_size();
                let page_mask = page_size - 1;
                let map_len = (total_len.max(page_size) + page_mask) & !page_mask;
                // SAFETY: anonymous private RW mapping for W^X JIT code publication.
                let raw = unsafe {
                    libc::mmap(
                        std::ptr::null_mut(),
                        map_len,
                        libc::PROT_READ | libc::PROT_WRITE,
                        libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                        -1,
                        0,
                    )
                };
                if raw == libc::MAP_FAILED || raw.is_null() {
                    return Err(InternalError(format!(
                        "MIPS32 JIT mmap fallback failed: {}",
                        io::Error::last_os_error()
                    )));
                }
                let ptr = raw.cast::<u8>();
                let ptr_addr = u32::try_from(ptr.addr())?;
                for off in &self_relocs {
                    MipsCodeSink::patch_imm32_at(&mut patched, *off, MipsGpr::T9, ptr_addr);
                }
                // SAFETY: `ptr` owns `map_len >= total_len` writable bytes.
                unsafe {
                    std::ptr::copy_nonoverlapping(patched.as_ptr(), ptr, total_len);
                    if libc::mprotect(raw, map_len, libc::PROT_READ | libc::PROT_EXEC) != 0 {
                        let err = io::Error::last_os_error();
                        libc::munmap(raw, map_len);
                        return Err(InternalError(format!(
                            "MIPS32 JIT mprotect(RX) failed: {err}"
                        )));
                    }
                    std::sync::atomic::fence(Ordering::Release);
                    flush_mips_icache(ptr, total_len);
                }
                guard
                    .fallback_chunks
                    .push(MprotectChunk { ptr, len: map_len });
                self.stats.live_chunks.fetch_add(1, Ordering::Relaxed);
                self.stats.allocated_chunks.fetch_add(1, Ordering::Relaxed);
                ptr.cast_const()
            };

        self.stats
            .compiled_functions
            .fetch_add(1, Ordering::Relaxed);
        Ok(entry_ptr)
    }
}

#[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
impl Drop for SharedJitArena {
    fn drop(&mut self) {
        let state = match self.state.get_mut() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        state.dual_map.free_all();
        let fallback_count = state.fallback_chunks.len();
        state.fallback_chunks.clear();
        if fallback_count > 0 {
            self.stats
                .live_chunks
                .fetch_sub(fallback_count, Ordering::Relaxed);
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
#[expect(
    clippy::unwrap_in_result,
    clippy::indexing_slicing,
    reason = "unit tests index known fixture methods and expect valid Cranelift IR"
)]
mod tests {
    use super::*;
    use crate::fast::{FastCompiler, FastJitContext, FlatHeapAbi};
    use ristretto_classfile::attributes::{Attribute, Instruction, MaxLocals, MaxStack};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags,
    };

    const TEST_HEAP: FlatHeapAbi = FlatHeapAbi {
        header_size: 16,
        mark_word_offset: 0,
        type_id_offset: 8,
        aux_offset: 12,
        block_mask: 0x7FFF,
        obj_start_bitmap_offset: 0,
        mark_bitmap_offset: 0,
        inline_cards_offset: 0,
        max_immix_object_size: 8192,
        card_shift: 9,
        card_dirty: 1,
        arena_always_contiguous: false,
        type_id_boolean_array: 1,
        type_id_byte_array: 2,
        type_id_char_array: 3,
        type_id_short_array: 4,
        type_id_int_array: 5,
        type_id_long_array: 6,
        type_id_float_array: 7,
        type_id_double_array: 8,
    };

    extern "C" fn stub_void() {}
    extern "C" fn stub_i64() -> i64 {
        0
    }
    extern "C" fn stub_i32() -> i32 {
        0
    }

    fn stub_symbols() -> Vec<(&'static str, *const u8)> {
        vec![
            (symbols::SAFEPOINT_POLL, stub_void as *const u8),
            (symbols::SATB_BARRIER, stub_void as *const u8),
            (symbols::CARD_MARK_SLOW, stub_void as *const u8),
            (symbols::ALLOC_OBJECT_SLOW, stub_i64 as *const u8),
            (symbols::NEWARRAY_SLOW, stub_i64 as *const u8),
            (symbols::ANEWARRAY_SLOW, stub_i64 as *const u8),
            (symbols::MULTIANEWARRAY_SLOW, stub_i64 as *const u8),
            (symbols::GETFIELD_SLOW, stub_i64 as *const u8),
            (symbols::PUTFIELD_SLOW, stub_void as *const u8),
            (symbols::GETSTATIC_SLOW, stub_i64 as *const u8),
            (symbols::PUTSTATIC_SLOW, stub_void as *const u8),
            (symbols::AASTORE_SLOW, stub_void as *const u8),
            (symbols::CHECKCAST_SLOW, stub_void as *const u8),
            (symbols::INSTANCEOF_SLOW, stub_i32 as *const u8),
            (symbols::LDC_SLOW, stub_i64 as *const u8),
            (symbols::INVOKE_SLOW, stub_i64 as *const u8),
            (symbols::THROW_NPE, stub_void as *const u8),
            (symbols::THROW_AIOOBE, stub_void as *const u8),
            (symbols::THROW_ARITH, stub_void as *const u8),
            (symbols::THROW_STACK_OVERFLOW, stub_void as *const u8),
            (symbols::ATHROW, stub_void as *const u8),
            (symbols::EXCEPTION_MATCHES, stub_i32 as *const u8),
            (symbols::TAKE_EXCEPTION, stub_i64 as *const u8),
            (symbols::CALL_SYNC_INTRINSIC, stub_i64 as *const u8),
        ]
    }

    #[test]
    fn shared_arena_frees_all_chunks_when_compiler_and_functions_drop() -> Result<()> {
        let compiler = FastCompiler::new()?;
        let live_chunks = compiler.live_chunks_counter();
        let syms = stub_symbols();
        let mut functions = Vec::with_capacity(32);

        for offset in 0..32i16 {
            let mut pool = ConstantPool::default();
            let this_class = pool.add_class("ArenaDropTest")?;
            let code_idx = pool.add_utf8("Code")?;
            let name_idx = pool.add_utf8(format!("add_{offset}"))?;
            let desc_idx = pool.add_utf8("(I)I")?;
            let instructions = vec![
                Instruction::Iload_0,
                Instruction::Sipush(offset),
                Instruction::Iadd,
                Instruction::Ireturn,
            ];
            let max_stack = instructions.max_stack(&pool)?;
            let mut method = Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: name_idx,
                descriptor_index: desc_idx,
                attributes: vec![],
            };
            let max_locals = instructions.max_locals(&pool, &method)?;
            method.attributes.push(Attribute::Code {
                name_index: code_idx,
                max_stack,
                max_locals,
                code: instructions,
                exception_table: vec![],
                attributes: vec![],
            });
            let cf = ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool: pool,
                this_class,
                methods: vec![method],
                ..Default::default()
            };
            let func = compiler.compile(&cf, &cf.methods[0], 0, 0, TEST_HEAP, &syms)?;
            functions.push((func, i32::from(offset)));
        }

        assert_eq!(compiler.arena_module_count(), 1);
        assert!(live_chunks.load(Ordering::Relaxed) >= 1);
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        assert_eq!(
            live_chunks.load(Ordering::Relaxed),
            1,
            "64 small methods must pack densely into a single 512 KiB DualMapChunk on Linux x86_64"
        );

        // Dropping the compiler while compiled functions remain live must keep executable pages mapped.
        drop(compiler);
        assert!(live_chunks.load(Ordering::Relaxed) >= 1);

        let flag = 0u8;
        let mut ctx = FastJitContext {
            tlab_cursor: std::ptr::null_mut(),
            tlab_limit: std::ptr::null_mut(),
            tlab_span_start: std::ptr::null_mut(),
            alloc_mark_word: 0,
            local_alloc_objects: 0,
            safepoint_flag: std::ptr::from_ref(&flag),
            satb_active: std::ptr::from_ref(&flag),
            card_table_bias: std::ptr::null_mut(),
            arena_base: 0,
            arena_len: 0,
            shadow_frame_top: std::ptr::null(),
            pending_exception: 0,
            vm_ctx: std::ptr::null_mut(),
            object_array_type_id: 0,
            call_depth: 0,
            vector_tids: std::ptr::null(),
            thin_lock_obj: 0,
            thin_lock_depth: 0,
            thin_lock_prev_len: 0,
            thin_lock_prev_objs: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
            thin_lock_prev_depths: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
            thin_lock_pad: 0,
            jit_stack_ptr: std::ptr::null_mut(),
            coop_budget: 0,
            coop_yield_pending: 0,
            bias_mark_pattern: 0,
            class_mirrors: std::ptr::null(),
            native_mem_occupancy: std::ptr::null(),
            cached_jni_env: std::ptr::null_mut(),
            gc_slot_state: std::ptr::null_mut(),
            gc_slot_shadow_frame_top: std::ptr::null_mut(),
            gc_slot_tlab_epoch: std::ptr::null(),
            instance_meta: std::ptr::null(),
            primary_displays: std::ptr::null(),
            native_mem_regions: std::ptr::null(),
            copy_memory_fast: std::ptr::null(),
            native_mem_last_slot: 0,
        };
        for (func, offset) in &functions {
            // SAFETY: `func` still retains `Arc<SharedJitArena>` keeping code pages RX.
            let out = unsafe { func.call_raw(&raw mut ctx, &[100]) };
            assert_eq!(i32::try_from(out).ok(), Some(100 + *offset));
        }

        // Dropping the final `FastFunction` releases `SharedJitArena` and frees every chunk.
        drop(functions);
        assert_eq!(live_chunks.load(Ordering::Relaxed), 0);
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "end-to-end direct self-call JIT compilation and execution test"
    )]
    fn direct_recursive_self_call_executes_without_call_ic() -> Result<()> {
        struct SelfCallInliner;
        impl crate::fast::InlineProvider for SelfCallInliner {
            fn with_inline_callee(
                &self,
                _caller_class_ptr: usize,
                _invoke_kind: u32,
                _cp_index: u16,
                _f: &mut crate::fast::InlineCalleeCallback<'_>,
            ) -> bool {
                false
            }

            fn is_tier2(&self) -> bool {
                true
            }

            fn is_statically_bound_self_call(
                &self,
                _caller_class_ptr: usize,
                _invoke_kind: u32,
                _cp_index: u16,
            ) -> bool {
                true
            }
        }

        static SLOW_INVOKES: AtomicUsize = AtomicUsize::new(0);
        extern "C" fn count_invoke_slow() -> i64 {
            SLOW_INVOKES.fetch_add(1, Ordering::Relaxed);
            0
        }

        let mut syms = stub_symbols();
        for (name, ptr) in &mut syms {
            if *name == symbols::INVOKE_SLOW {
                *ptr = count_invoke_slow as *const u8;
            }
        }
        let compiler = FastCompiler::new()?;

        // `static int fib(int n) { if (n <= 1) return n; return fib(n - 1) + fib(n - 2); }`
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("DirectFib")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("fib")?;
        let desc_idx = pool.add_utf8("(I)I")?;
        let self_ref = pool.add_method_ref(this_class, "fib", "(I)I")?;
        let instructions = vec![
            Instruction::Iload_0,
            Instruction::Iconst_1,
            Instruction::If_icmpgt(5),
            Instruction::Iload_0,
            Instruction::Ireturn,
            Instruction::Iload_0,
            Instruction::Iconst_1,
            Instruction::Isub,
            Instruction::Invokestatic(self_ref),
            Instruction::Iload_0,
            Instruction::Iconst_2,
            Instruction::Isub,
            Instruction::Invokestatic(self_ref),
            Instruction::Iadd,
            Instruction::Ireturn,
        ];
        let max_stack = instructions.max_stack(&pool)?;
        let mut method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![],
        };
        let max_locals = instructions.max_locals(&pool, &method)?;
        method.attributes.push(Attribute::Code {
            name_index: code_idx,
            max_stack,
            max_locals,
            code: instructions,
            exception_table: vec![],
            attributes: vec![],
        });
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![method],
            ..Default::default()
        };
        let func = compiler.compile_with_inliner(
            &cf,
            &cf.methods[0],
            1,
            1,
            TEST_HEAP,
            &syms,
            &SelfCallInliner,
        )?;
        let flag = 0u8;
        let mut ctx = FastJitContext {
            tlab_cursor: std::ptr::null_mut(),
            tlab_limit: std::ptr::null_mut(),
            tlab_span_start: std::ptr::null_mut(),
            alloc_mark_word: 0,
            local_alloc_objects: 0,
            safepoint_flag: std::ptr::from_ref(&flag),
            satb_active: std::ptr::from_ref(&flag),
            card_table_bias: std::ptr::null_mut(),
            arena_base: 0,
            arena_len: 0,
            shadow_frame_top: std::ptr::null(),
            pending_exception: 0,
            vm_ctx: std::ptr::null_mut(),
            object_array_type_id: 0,
            call_depth: 0,
            vector_tids: std::ptr::null(),
            thin_lock_obj: 0,
            thin_lock_depth: 0,
            thin_lock_prev_len: 0,
            thin_lock_prev_objs: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
            thin_lock_prev_depths: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
            thin_lock_pad: 0,
            jit_stack_ptr: std::ptr::null_mut(),
            coop_budget: 0,
            coop_yield_pending: 0,
            bias_mark_pattern: 0,
            class_mirrors: std::ptr::null(),
            native_mem_occupancy: std::ptr::null(),
            cached_jni_env: std::ptr::null_mut(),
            gc_slot_state: std::ptr::null_mut(),
            gc_slot_shadow_frame_top: std::ptr::null_mut(),
            gc_slot_tlab_epoch: std::ptr::null(),
            instance_meta: std::ptr::null(),
            primary_displays: std::ptr::null(),
            native_mem_regions: std::ptr::null(),
            copy_memory_fast: std::ptr::null(),
            native_mem_last_slot: 0,
        };
        // SAFETY: `func` is a finalized native JIT function compiled in `compiler`'s arena.
        let out = unsafe { func.call_raw(&raw mut ctx, &[10]) };
        assert_eq!(i32::try_from(out).ok(), Some(55));
        assert_eq!(ctx.call_depth, 0);
        assert!(ctx.shadow_frame_top.is_null());
        assert_eq!(SLOW_INVOKES.load(Ordering::Relaxed), 0);
        assert_eq!(count_invoke_slow(), 0);
        assert_eq!(SLOW_INVOKES.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[test]
    fn release_all_ic_owners_breaks_cyclic_fast_functions_and_frees_arena() -> Result<()> {
        let compiler = FastCompiler::new()?;
        let cloned_compiler = compiler.clone();
        let live_chunks = compiler.live_chunks_counter();
        let syms = stub_symbols();

        let compile_stub =
            |c: &FastCompiler, name: &str| -> Result<Arc<crate::fast::FastFunction>> {
                let mut pool = ConstantPool::default();
                let this_class = pool.add_class("CycleDropTest")?;
                let code_idx = pool.add_utf8("Code")?;
                let name_idx = pool.add_utf8(name)?;
                let desc_idx = pool.add_utf8("(I)I")?;
                let instructions = vec![Instruction::Iload_0, Instruction::Ireturn];
                let max_stack = instructions.max_stack(&pool)?;
                let mut method = Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: name_idx,
                    descriptor_index: desc_idx,
                    attributes: vec![],
                };
                let max_locals = instructions.max_locals(&pool, &method)?;
                method.attributes.push(Attribute::Code {
                    name_index: code_idx,
                    max_stack,
                    max_locals,
                    code: instructions,
                    exception_table: vec![],
                    attributes: vec![],
                });
                let cf = ClassFile {
                    access_flags: ClassAccessFlags::PUBLIC,
                    constant_pool: pool,
                    this_class,
                    methods: vec![method],
                    ..Default::default()
                };
                Ok(Arc::new(c.compile(
                    &cf,
                    &cf.methods[0],
                    0,
                    0,
                    TEST_HEAP,
                    &syms,
                )?))
            };

        let f1 = compile_stub(&compiler, "f1")?;
        let f2 = compile_stub(&cloned_compiler, "f2")?;
        let external_owner = Arc::new(99u64);
        let weak_f1 = Arc::downgrade(&f1);
        let weak_f2 = Arc::downgrade(&f2);
        let weak_ext = Arc::downgrade(&external_owner);

        // Form a mutual recursion cycle `f1 -> f2 -> f1` (with `f2` wrapped in a tuple like
        // polymorphic MethodHandle IC owners) plus a retained external handle.
        f1.ic_table()
            .retain_owner(Arc::new((Arc::clone(&f2), Arc::clone(&external_owner))));
        f2.ic_table().retain_owner(f1.clone());
        drop(external_owner);
        drop(f1);
        drop(f2);
        drop(cloned_compiler);

        // Exercise dead-weak pruning in `track_ic_table` (>= 1024 entries) while ensuring
        // live cyclic tables (`f1`, `f2`) stay tracked for `release_all_ic_owners`.
        for _ in 0..1025 {
            let ephemeral = Arc::new(crate::fast::abi::FastIcTable::new(
                0,
                0,
                0,
                0,
                0,
                0,
                Vec::new(),
            ));
            compiler.track_ic_table(&ephemeral);
        }

        // Before teardown, the cycle keeps both compiled functions and the external owner alive.
        assert!(weak_f1.strong_count() > 0);
        assert!(weak_f2.strong_count() > 0);
        assert!(weak_ext.strong_count() > 0);

        compiler.release_all_ic_owners();
        drop(compiler);

        assert_eq!(weak_f1.strong_count(), 0);
        assert_eq!(weak_f2.strong_count(), 0);
        assert_eq!(weak_ext.strong_count(), 0);
        assert_eq!(live_chunks.load(Ordering::Relaxed), 0);
        Ok(())
    }

    #[test]
    #[cfg(not(any(
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux")
    )))]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises ChunkedArenaProvider and SharedJitArena fallback publish/free"
    )]
    fn chunked_arena_provider_and_jit_module_fallback_publish_and_free() -> Result<()> {
        // 1. Direct ChunkedArenaProvider allocation across Executable/Writable/ReadOnly + growth + free.
        stub_void();
        assert_eq!(stub_i64(), 0);
        assert_eq!(stub_i32(), 0);
        let live = Arc::new(AtomicUsize::new(0));
        let allocs = Arc::new(AtomicUsize::new(0));
        let mut provider = ChunkedArenaProvider::new(Arc::clone(&live), Arc::clone(&allocs));
        let _ = provider
            .allocate(64, 16, JITMemoryKind::Executable)
            .expect("exec alloc");
        let _ = provider
            .allocate(64, 16, JITMemoryKind::Writable)
            .expect("write alloc");
        let _ = provider
            .allocate(64, 16, JITMemoryKind::ReadOnly)
            .expect("ro alloc");
        // Trigger a second chunk via a large allocation > INITIAL_CHUNK_BYTES.
        let _ = provider
            .allocate(INITIAL_CHUNK_BYTES + 4096, 16, JITMemoryKind::Executable)
            .expect("large alloc");
        provider.finalize(BranchProtection::None).expect("finalize");
        assert!(live.load(Ordering::Relaxed) >= 2);
        // SAFETY: test owns `provider` exclusively and never executes allocated bytes.
        unsafe {
            provider.free_memory();
        }
        assert_eq!(live.load(Ordering::Relaxed), 0);

        // 2. SharedJitArena relocation handling (Abs8, X86PCRel4, X86CallPCRel4 helper, GOT/rejection)
        //    plus fallback publish path when dual_map is disabled.
        let isa_builder =
            cranelift::native::builder().map_err(crate::Error::UnsupportedTargetISA)?;
        let flags = settings::Flags::new(settings::builder());
        let owned_isa = isa_builder.finish(flags)?;
        let compiler = FastCompiler::new()?;
        let syms = stub_symbols();
        let arena = SharedJitArena::new(&owned_isa, &syms, Arc::new(ArenaStats::default()))?;
        assert!(format!("{arena:?}").contains("SharedJitArena"));
        assert!(!arena.matches_symbols(&[]));
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            use codegen::binemit::Reloc;
            use codegen::ir::UserExternalName;

            let mut reloc_func = Function::new();
            let helper_ref = reloc_func.declare_imported_user_function(UserExternalName {
                namespace: 0,
                index: 0,
            });
            let self_ref = reloc_func.declare_imported_user_function(UserExternalName {
                namespace: SELF_CALL_NAMESPACE,
                index: 0,
            });
            let bad_ns_ref = reloc_func.declare_imported_user_function(UserExternalName {
                namespace: 99,
                index: 0,
            });
            let mut guard = arena
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let buf = [0x90u8; 32];
            // Valid Abs8 + X86PCRel4(self) + X86CallPCRel4(helper) -> succeeds in dual_map.
            let ok_relocs = [
                MachReloc {
                    offset: 0,
                    kind: Reloc::Abs8,
                    target: codegen::RelocTarget::ExternalName(ExternalName::User(helper_ref)),
                    addend: 0,
                },
                MachReloc {
                    offset: 8,
                    kind: Reloc::X86PCRel4,
                    target: codegen::RelocTarget::ExternalName(ExternalName::User(self_ref)),
                    addend: -4,
                },
                MachReloc {
                    offset: 16,
                    kind: Reloc::X86CallPCRel4,
                    target: codegen::RelocTarget::ExternalName(ExternalName::User(helper_ref)),
                    addend: -4,
                },
            ];
            assert!(
                arena
                    .try_publish_dual_map(&mut guard.dual_map, &reloc_func, 16, &buf, &ok_relocs)
                    .is_some()
            );
            // Rejection cases: non-User target, bad Abs8, bad X86PCRel4, bad helper namespace,
            // bad X86GOTPCRel4, unsupported Reloc kind.
            let bad_cases = [
                MachReloc {
                    offset: 0,
                    kind: Reloc::Abs8,
                    target: codegen::RelocTarget::ExternalName(ExternalName::testcase("non_user")),
                    addend: 0,
                },
                MachReloc {
                    offset: 0,
                    kind: Reloc::Abs8,
                    target: codegen::RelocTarget::ExternalName(ExternalName::User(self_ref)),
                    addend: 0,
                },
                MachReloc {
                    offset: 0,
                    kind: Reloc::X86PCRel4,
                    target: codegen::RelocTarget::ExternalName(ExternalName::User(helper_ref)),
                    addend: 0,
                },
                MachReloc {
                    offset: 0,
                    kind: Reloc::X86CallPCRel4,
                    target: codegen::RelocTarget::ExternalName(ExternalName::User(bad_ns_ref)),
                    addend: 0,
                },
                MachReloc {
                    offset: 0,
                    kind: Reloc::X86GOTPCRel4,
                    target: codegen::RelocTarget::ExternalName(ExternalName::User(self_ref)),
                    addend: 0,
                },
                MachReloc {
                    offset: 0,
                    kind: Reloc::Abs4,
                    target: codegen::RelocTarget::ExternalName(ExternalName::User(helper_ref)),
                    addend: 0,
                },
            ];
            for bad in bad_cases {
                assert!(
                    arena
                        .try_publish_dual_map(&mut guard.dual_map, &reloc_func, 16, &buf, &[bad])
                        .is_none()
                );
            }
            guard.dual_map.disabled = true;
            // Exercise `alloc` returning None immediately when disabled.
            assert!(guard.dual_map.alloc(64, 16, &[]).is_none());
        }
        // Compile a simple method via FastCompiler for `Debug for FastFunction` coverage,
        // and publish a Cranelift-compiled function through `SharedJitArena::publish_compiled_function`
        // while dual-map is disabled so the `JITModule` + `ChunkedArenaProvider` fallback path runs!
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("FallbackArenaTest")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("id")?;
        let desc_idx = pool.add_utf8("(I)I")?;
        let instructions = vec![Instruction::Iload_0, Instruction::Ireturn];
        let max_stack = instructions.max_stack(&pool)?;
        let mut method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: Vec::new(),
        };
        let max_locals = instructions.max_locals(&pool, &method)?;
        method.attributes.push(Attribute::Code {
            name_index: code_idx,
            max_stack,
            max_locals,
            code: instructions,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        });
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![method],
            ..Default::default()
        };
        let func = compiler.compile(&cf, &cf.methods[0], 0, 0, TEST_HEAP, &syms)?;
        assert!(format!("{func:?}").contains("FastFunction"));

        let mut sig = Signature::new(owned_isa.default_call_conv());
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig.clone();
        ctx.func.name = codegen::ir::UserFuncName::default();
        {
            use cranelift::frontend::{FunctionBuilder, FunctionBuilderContext};
            use cranelift::prelude::InstBuilder;
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let p0 = b.block_params(entry)[0];
            b.ins().return_(&[p0]);
            b.seal_all_blocks();
            b.finalize(owned_isa.frontend_config());
        }
        let mut ctrl = codegen::control::ControlPlane::default();
        let artifact = ctx
            .compile(owned_isa.as_ref(), &mut ctrl)
            .expect("fallback compile");
        let min_align = u64::from(artifact.buffer.min_alignment);
        let code_buf = artifact.code_buffer().to_vec();
        let relocs = artifact.buffer.relocs().to_vec();
        let ptr =
            arena.publish_compiled_function(&sig, &ctx.func, min_align, &code_buf, &relocs)?;
        assert!(!ptr.is_null());

        // Also publish a function containing a SELF_CALL_NAMESPACE relocation through the
        // fallback JITModule path so `ModuleRelocTarget::User -> FunctionOffset` is covered!
        #[cfg(target_arch = "x86_64")]
        {
            use codegen::binemit::Reloc;
            use codegen::ir::UserExternalName;

            let mut self_func = Function::new();
            let self_ref = self_func.declare_imported_user_function(UserExternalName {
                namespace: SELF_CALL_NAMESPACE,
                index: 0,
            });
            let self_code = [0xE8u8, 0x00, 0x00, 0x00, 0x00, 0xC3];
            let self_relocs = [MachReloc {
                offset: 1,
                kind: Reloc::X86CallPCRel4,
                target: codegen::RelocTarget::ExternalName(ExternalName::User(self_ref)),
                addend: -4,
            }];
            let ptr2 =
                arena.publish_compiled_function(&sig, &self_func, 16, &self_code, &self_relocs)?;
            assert!(!ptr2.is_null());
        }
        drop(arena);
        Ok(())
    }
}
