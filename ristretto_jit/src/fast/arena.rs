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

use crate::Error::InternalError;
use crate::Result;
use crate::fast::abi::symbols;
use crate::fast::compiler::{FastHelpers, jit_cos, jit_drem, jit_frem, jit_sin};
use cranelift::codegen::MachReloc;
use cranelift::codegen::ir::{ExtFuncData, ExternalName, Function, UserExternalName};
use cranelift::codegen::isa::{OwnedTargetIsa, TargetIsa};
use cranelift::jit::{
    ArenaMemoryProvider, BranchProtection, JITBuilder, JITMemoryKind, JITMemoryProvider, JITModule,
};
use cranelift::module::{
    FuncId, Linkage, Module, ModuleReloc, ModuleResult, default_libcall_names,
};
use cranelift::prelude::*;
use std::fmt::{Debug, Formatter};
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Starting size for the first executable arena chunk (512 KiB).
///
/// Kept moderate because `region::alloc` uses `MEM_RESERVE | MEM_COMMIT` on Windows, so overly
/// large initial reservations would consume commit charge up front.
const INITIAL_CHUNK_BYTES: usize = 512 * 1024;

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
struct ChunkedArenaProvider {
    chunks: Vec<ArenaMemoryProvider>,
    /// Index of the first chunk that may hold newly allocated, unfinalized segments.
    dirty_from: usize,
    next_chunk_size: usize,
    live_chunks: Arc<AtomicUsize>,
    allocated_chunks: Arc<AtomicUsize>,
}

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

/// Pre-declared external runtime helper metadata stored once per [`SharedJitArena`].
#[derive(Clone)]
struct HelperDecl {
    func_id: FuncId,
    signature: Signature,
}

impl HelperDecl {
    fn import_into(&self, func: &mut Function) -> codegen::ir::FuncRef {
        let signature = func.import_signature(self.signature.clone());
        let user_name_ref = func.declare_imported_user_function(UserExternalName {
            namespace: 0,
            index: self.func_id.as_u32(),
        });
        func.import_function(ExtFuncData {
            name: ExternalName::user(user_name_ref),
            signature,
            colocated: false,
            patchable: false,
        })
    }
}

/// Immutable table of pre-declared helper [`FuncId`]s and Cranelift [`Signature`]s.
///
/// Because every helper uses `Linkage::Import` and lives in the shared [`JITModule`], any thread
/// can import all 26 helpers into its own [`Function`] lock-free without touching the `JITModule`.
#[derive(Clone)]
pub(crate) struct HelperDecls {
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
    fn build<F>(isa: &dyn TargetIsa, mut declare: F) -> Result<Self>
    where
        F: FnMut(&str, Signature) -> Result<FuncId>,
    {
        let ptr = isa.pointer_type();
        let call_conv = isa.default_call_conv();
        let mut decl = |name: &str, params: &[Type], returns: &[Type]| -> Result<HelperDecl> {
            let mut sig = Signature::new(call_conv);
            for &p in params {
                sig.params.push(AbiParam::new(p));
            }
            for &r in returns {
                sig.returns.push(AbiParam::new(r));
            }
            let func_id = declare(name, sig.clone())?;
            Ok(HelperDecl {
                func_id,
                signature: sig,
            })
        };

        Ok(Self {
            // (ctx)
            safepoint_poll: decl(symbols::SAFEPOINT_POLL, &[ptr], &[])?,
            // (ctx, old_ref: i64)
            satb_barrier: decl(symbols::SATB_BARRIER, &[ptr, types::I64], &[])?,
            // (ctx, owner: i64, slot_addr: i64)
            card_mark_slow: decl(symbols::CARD_MARK_SLOW, &[ptr, types::I64, types::I64], &[])?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, ic_ptr: ptr, ic_table_ptr: ptr) -> i64
            alloc_object_slow: decl(
                symbols::ALLOC_OBJECT_SLOW,
                &[ptr, types::I32, ptr, types::I32, ptr, ptr],
                &[types::I64],
            )?,
            // (ctx, bci: i32, atype_code: i32, count: i32) -> i64
            newarray_slow: decl(
                symbols::NEWARRAY_SLOW,
                &[ptr, types::I32, types::I32, types::I32],
                &[types::I64],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, count: i32, ic_ptr: ptr, ic_table_ptr: ptr) -> i64
            anewarray_slow: decl(
                symbols::ANEWARRAY_SLOW,
                &[ptr, types::I32, ptr, types::I32, types::I32, ptr, ptr],
                &[types::I64],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, dims_ptr: ptr, dims_len: i32) -> i64
            multianewarray_slow: decl(
                symbols::MULTIANEWARRAY_SLOW,
                &[ptr, types::I32, ptr, types::I32, ptr, types::I32],
                &[types::I64],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, obj: i64, ic_ptr: ptr, ic_table_ptr: ptr) -> i64
            getfield_slow: decl(
                symbols::GETFIELD_SLOW,
                &[ptr, types::I32, ptr, types::I32, types::I64, ptr, ptr],
                &[types::I64],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, obj: i64, val: i64, ic_ptr: ptr, ic_table_ptr: ptr)
            putfield_slow: decl(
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
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, ic_ptr: ptr, ic_table_ptr: ptr) -> i64
            getstatic_slow: decl(
                symbols::GETSTATIC_SLOW,
                &[ptr, types::I32, ptr, types::I32, ptr, ptr],
                &[types::I64],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, val: i64, ic_ptr: ptr, ic_table_ptr: ptr)
            putstatic_slow: decl(
                symbols::PUTSTATIC_SLOW,
                &[ptr, types::I32, ptr, types::I32, types::I64, ptr, ptr],
                &[],
            )?,
            // (ctx, bci: i32, arr: i64, idx: i32, val: i64, ic_ptr: ptr)
            aastore_slow: decl(
                symbols::AASTORE_SLOW,
                &[ptr, types::I32, types::I64, types::I32, types::I64, ptr],
                &[],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, obj: i64, ic_ptr: ptr, ic_table_ptr: ptr)
            checkcast_slow: decl(
                symbols::CHECKCAST_SLOW,
                &[ptr, types::I32, ptr, types::I32, types::I64, ptr, ptr],
                &[],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, obj: i64, ic_ptr: ptr, ic_table_ptr: ptr) -> i32
            instanceof_slow: decl(
                symbols::INSTANCEOF_SLOW,
                &[ptr, types::I32, ptr, types::I32, types::I64, ptr, ptr],
                &[types::I32],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, ic_ptr: ptr, ic_table_ptr: ptr) -> i64
            ldc_slow: decl(
                symbols::LDC_SLOW,
                &[ptr, types::I32, ptr, types::I32, ptr, ptr],
                &[types::I64],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, kind: i32, cp_idx: i32, ic_ptr: ptr, ic_table_ptr: ptr, args_ptr: ptr, nargs: i32) -> i64
            invoke_slow: decl(
                symbols::INVOKE_SLOW,
                &[
                    ptr,
                    types::I32,
                    ptr,
                    types::I32,
                    types::I32,
                    ptr,
                    ptr,
                    ptr,
                    types::I32,
                ],
                &[types::I64],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, method_ptr: ptr, cp_idx: i32, ic_ptr: ptr, ic_table_ptr: ptr, args_ptr: ptr, nargs: i32) -> i64
            invokedynamic_slow: decl(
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
            )?,
            // (ctx, bci: i32, obj: i64)
            monitorenter: decl(symbols::MONITORENTER, &[ptr, types::I32, types::I64], &[])?,
            // (ctx, class_ptr: ptr) -> i64
            monitorenter_static: decl(symbols::MONITORENTER_STATIC, &[ptr, ptr], &[types::I64])?,
            // (ctx, bci: i32, obj: i64)
            monitorexit: decl(symbols::MONITOREXIT, &[ptr, types::I32, types::I64], &[])?,
            // (ctx, bci: i32)
            throw_npe: decl(symbols::THROW_NPE, &[ptr, types::I32], &[])?,
            // (ctx, bci: i32, idx: i32, len: i32)
            throw_aioobe: decl(
                symbols::THROW_AIOOBE,
                &[ptr, types::I32, types::I32, types::I32],
                &[],
            )?,
            // (ctx, bci: i32)
            throw_arith: decl(symbols::THROW_ARITH, &[ptr, types::I32], &[])?,
            // (ctx, bci: i32)
            throw_stack_overflow: decl(symbols::THROW_STACK_OVERFLOW, &[ptr, types::I32], &[])?,
            // (ctx, bci: i32, exc: i64)
            athrow: decl(symbols::ATHROW, &[ptr, types::I32, types::I64], &[])?,
            // (ctx, class_ptr: ptr, catch_type_idx: i32) -> i32
            exception_matches: decl(
                symbols::EXCEPTION_MATCHES,
                &[ptr, ptr, types::I32],
                &[types::I32],
            )?,
            // (ctx) -> i64
            take_exception: decl(symbols::TAKE_EXCEPTION, &[ptr], &[types::I64])?,
            // (ctx, desc_ptr: ptr, args_ptr: ptr) -> i64
            call_sync_intrinsic: decl(
                symbols::CALL_SYNC_INTRINSIC,
                &[ptr, ptr, ptr],
                &[types::I64],
            )?,
            // (ctx, site_id: i32, ic_table_ptr: ptr, vals_ptr: ptr, nvals: i32) -> i64
            deopt_trap: decl(
                symbols::DEOPT_TRAP,
                &[ptr, types::I32, ptr, ptr, types::I32],
                &[types::I64],
            )?,
            // (a: f32, b: f32) -> f32
            frem: decl(symbols::FREM, &[types::F32, types::F32], &[types::F32])?,
            // (a: f64, b: f64) -> f64
            drem: decl(symbols::DREM, &[types::F64, types::F64], &[types::F64])?,
            // (a: f64) -> f64
            sin: decl(symbols::SIN, &[types::F64], &[types::F64])?,
            // (a: f64) -> f64
            cos: decl(symbols::COS, &[types::F64], &[types::F64])?,
        })
    }

    /// Creates synthetic helper declarations for offline/cross-target codegen verification tests.
    #[cfg(test)]
    pub(crate) fn for_isa_only(isa: &dyn TargetIsa) -> Result<Self> {
        let mut next_id = 0u32;
        Self::build(isa, |_name, _sig| {
            let id = FuncId::from_u32(next_id);
            next_id = next_id.saturating_add(1);
            Ok(id)
        })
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

/// Shared [`JITModule`] arena owned jointly by [`FastCompiler`](super::FastCompiler) and all
/// [`FastFunction`](super::abi::FastFunction)s published into it.
pub(crate) struct SharedJitArena {
    helper_symbols: Vec<(String, usize)>,
    helper_decls: HelperDecls,
    module: Mutex<Option<JITModule>>,
    stats: Arc<ArenaStats>,
}

impl Debug for SharedJitArena {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedJitArena")
            .field("helper_count", &self.helper_symbols.len())
            .finish_non_exhaustive()
    }
}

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
        for &(name, ptr) in helper_symbols {
            jit_builder.symbol(name, ptr);
            snapshot.push((name.to_owned(), ptr as usize));
        }
        jit_builder.memory_provider(Box::new(ChunkedArenaProvider::new(
            Arc::clone(&stats.live_chunks),
            Arc::clone(&stats.allocated_chunks),
        )));
        let mut jit_module = JITModule::new(jit_builder);
        let helper_decls = HelperDecls::build(target_isa.as_ref(), |name, sig| {
            jit_module
                .declare_function(name, Linkage::Import, &sig)
                .map_err(|e| InternalError(format!("Failed to declare {name}: {e}")))
        })?;
        stats.module_count.fetch_add(1, Ordering::Relaxed);
        Ok(Self {
            helper_symbols: snapshot,
            helper_decls,
            module: Mutex::new(Some(jit_module)),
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
            .module
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(jit_module) = guard.as_mut() else {
            return Err(InternalError("shared JIT arena already freed".to_owned()));
        };
        let func_id = jit_module.declare_anonymous_function(signature)?;
        let relocs: Vec<ModuleReloc> = mach_relocs
            .iter()
            .map(|reloc| ModuleReloc::from_mach_reloc(reloc, func, func_id))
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

impl Drop for SharedJitArena {
    fn drop(&mut self) {
        let module = match self.module.get_mut() {
            Ok(m) => m,
            Err(e) => e.into_inner(),
        };
        if let Some(module) = module.take() {
            // SAFETY: this `Arc<SharedJitArena>` is the final owner of every `FastFunction` and
            // `FastCompiler` referencing this module's executable memory.
            unsafe {
                module.free_memory();
            }
        }
    }
}

#[cfg(test)]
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
            let Some(method) = cf.methods.first() else {
                return Err(InternalError("missing test method".to_owned()));
            };
            let func = compiler.compile(&cf, method, 0, 0, TEST_HEAP, &syms)?;
            functions.push((func, i32::from(offset)));
        }

        assert_eq!(compiler.arena_module_count(), 1);
        assert!(live_chunks.load(Ordering::Relaxed) >= 1);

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
}
