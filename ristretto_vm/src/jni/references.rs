//! Scoped local, global, and weak-global JNI reference tables with generation-validated tagged
//! handles (`jobject`, `jclass`, `jstring`, `jarray`, `jweak`).
//!
//! Handle bit encoding (non-zero pointer-sized integer):
//! - Bits `0..2`: reference kind tag (`0b01` = Local, `0b10` = Global, `0b11` = `WeakGlobal`)
//! - Bits `2..32`: 30-bit slot index (up to 1,073,741,824 concurrent slots)
//! - Bits `32..64` (on 64-bit targets): 32-bit monotonic generation counter catching stale handles

use super::types::{JObjectRefType, jobject};
use parking_lot::RwLock;
use ristretto_classloader::{GcObject, GcObjectWeak, Value};
use ristretto_gc::ReferenceKind;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, Ordering};

const TAG_MASK: usize = 0b11;
const TAG_LOCAL: usize = 0b01;
const TAG_GLOBAL: usize = 0b10;
const TAG_WEAK_GLOBAL: usize = 0b11;

#[cfg(target_pointer_width = "64")]
const INDEX_BITS: u32 = 30;
#[cfg(not(target_pointer_width = "64"))]
const INDEX_BITS: u32 = 20;

const INDEX_MASK: usize = (1usize << INDEX_BITS) - 1;
/// Number of upper handle bits available for generation validation (`32` on 64-bit, `10` on 32-bit).
const GEN_BITS: u32 = usize::BITS - 2 - INDEX_BITS;
const GEN_MASK: u32 = if GEN_BITS >= 32 {
    u32::MAX
} else {
    (1u32 << GEN_BITS) - 1
};
/// Coprime stride for seeding per-thread `LocalRefTable` generations so handles from different
/// threads do not trivially collide at slot 0 / generation 1.
const LOCAL_GEN_SEED_STRIDE: u32 = if GEN_BITS >= 32 { 0x0001_0003 } else { 37 };

static NEXT_LOCAL_GEN_SEED: AtomicU32 = AtomicU32::new(1);

#[inline]
const fn next_gen(current: u32) -> u32 {
    let next = current.wrapping_add(1) & GEN_MASK;
    if next == 0 { 1 } else { next }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RefKind {
    Local,
    Global,
    WeakGlobal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DecodedHandle {
    pub(crate) kind: RefKind,
    pub(crate) index: usize,
    pub(crate) generation: u32,
}

#[inline]
fn encode_handle(kind: RefKind, index: usize, generation: u32) -> jobject {
    let tag = match kind {
        RefKind::Local => TAG_LOCAL,
        RefKind::Global => TAG_GLOBAL,
        RefKind::WeakGlobal => TAG_WEAK_GLOBAL,
    };
    let shifted_gen = (generation as usize).wrapping_shl(2 + INDEX_BITS);
    let raw = shifted_gen | ((index & INDEX_MASK) << 2) | tag;
    std::ptr::without_provenance_mut::<c_void>(raw)
}

#[inline]
#[expect(
    clippy::cast_possible_truncation,
    reason = "generation occupies upper bits of handle word"
)]
pub(crate) fn decode_handle(handle: jobject) -> Option<DecodedHandle> {
    if handle.is_null() {
        return None;
    }
    let raw = handle.addr();
    let kind = match raw & TAG_MASK {
        TAG_LOCAL => RefKind::Local,
        TAG_GLOBAL => RefKind::Global,
        TAG_WEAK_GLOBAL => RefKind::WeakGlobal,
        _ => return None,
    };
    let index = (raw >> 2) & INDEX_MASK;
    let generation = raw.wrapping_shr(2 + INDEX_BITS) as u32;
    Some(DecodedHandle {
        kind,
        index,
        generation,
    })
}

#[derive(Debug)]
struct LocalSlot {
    object: Option<GcObject>,
    generation: u32,
}

#[derive(Clone, Copy, Debug)]
struct LocalFrame {
    start: usize,
    capacity: usize,
    /// `true` for the root frame and frames pushed by `enter_native_call` (JNI `PopLocalFrame`
    /// must not pop native-call boundary frames).
    is_boundary: bool,
}

/// Per-thread stack of JNI local reference frames.
#[derive(Debug)]
pub(crate) struct LocalRefTable {
    slots: Vec<LocalSlot>,
    frames: Vec<LocalFrame>,
    /// Monotonic generation counter across all slot allocations/reuses (including after frame pop)
    /// so stale handles from popped frames can never alias newly allocated local references.
    next_generation: u32,
}

impl Default for LocalRefTable {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalRefTable {
    /// Default JNI local reference frame capacity per JNI spec (§4: Local References).
    pub(crate) const DEFAULT_FRAME_CAPACITY: usize = 16;

    /// Creates a new local reference table with one root boundary frame and a thread-distinct
    /// generation seed.
    #[must_use]
    pub(crate) fn new() -> Self {
        let raw_seed = NEXT_LOCAL_GEN_SEED.fetch_add(LOCAL_GEN_SEED_STRIDE, Ordering::Relaxed);
        let seed = raw_seed & GEN_MASK;
        Self {
            slots: Vec::with_capacity(Self::DEFAULT_FRAME_CAPACITY),
            frames: vec![LocalFrame {
                start: 0,
                capacity: Self::DEFAULT_FRAME_CAPACITY,
                is_boundary: true,
            }],
            next_generation: if seed == 0 { 1 } else { seed },
        }
    }

    #[inline]
    fn alloc_generation(&mut self) -> u32 {
        let generation = self.next_generation;
        self.next_generation = next_gen(self.next_generation);
        generation
    }

    /// Number of active local reference frames (1 = root frame only).
    #[must_use]
    pub(crate) fn frame_depth(&self) -> usize {
        self.frames.len()
    }

    /// Returns `true` if the top frame was pushed by `PushLocalFrame` (i.e. not a root or
    /// native-call boundary frame) and may be popped by `PopLocalFrame`.
    #[must_use]
    pub(crate) fn can_pop_user_frame(&self) -> bool {
        self.frames.last().is_some_and(|frame| !frame.is_boundary)
    }

    fn push_frame_inner(&mut self, capacity: usize, is_boundary: bool) -> bool {
        let cap = capacity.max(Self::DEFAULT_FRAME_CAPACITY);
        if self
            .slots
            .len()
            .checked_add(cap)
            .is_none_or(|total| total > INDEX_MASK)
        {
            return false;
        }
        if self.slots.try_reserve(cap).is_err() {
            return false;
        }
        let start = self.slots.len();
        self.frames.push(LocalFrame {
            start,
            capacity: cap,
            is_boundary,
        });
        true
    }

    /// Pushes a new user local reference frame (`PushLocalFrame`) with the requested capacity.
    ///
    /// Returns `false` if reserving space for `capacity` slots would exceed handle index bounds
    /// or fail with OOM.
    pub(crate) fn push_frame(&mut self, capacity: usize) -> bool {
        self.push_frame_inner(capacity, false)
    }

    /// Pushes a native-call boundary frame (used on re-entrant `enter_native_call`) that cannot
    /// be popped by user `PopLocalFrame` calls.
    pub(crate) fn push_native_boundary_frame(&mut self, capacity: usize) -> bool {
        self.push_frame_inner(capacity, true)
    }

    /// Ensures the current top local frame can hold at least `capacity` additional local refs.
    pub(crate) fn ensure_capacity(&mut self, capacity: usize) -> bool {
        let top_start = self.frames.last().map_or(0, |f| f.start);
        let free_in_top = self.slots.get(top_start..).map_or(0, |slice| {
            slice.iter().filter(|slot| slot.object.is_none()).count()
        });
        let additional = capacity.saturating_sub(free_in_top);
        if self
            .slots
            .len()
            .checked_add(additional)
            .is_none_or(|total| total > INDEX_MASK)
        {
            return false;
        }
        if self.slots.try_reserve(additional).is_err() {
            return false;
        }
        let (active, _) = self.top_frame_count();
        if let Some(top) = self.frames.last_mut() {
            top.capacity = top.capacity.max(active.saturating_add(capacity));
        }
        true
    }

    /// Number of active local refs in the top frame (for `-Xcheck:jni` capacity diagnostics).
    #[must_use]
    pub(crate) fn top_frame_count(&self) -> (usize, usize) {
        let Some(top) = self.frames.last() else {
            return (0, Self::DEFAULT_FRAME_CAPACITY);
        };
        let active = self.slots.get(top.start..).map_or(0, |slice| {
            slice.iter().filter(|slot| slot.object.is_some()).count()
        });
        (active, top.capacity)
    }

    /// Creates a new local reference in the top frame, returning `NULL` if `value` is null.
    pub(crate) fn add(&mut self, value: &Value) -> jobject {
        let Value::Object(Some(gc_obj)) = value else {
            return null_mut();
        };
        self.add_gc(gc_obj.rooted_clone())
    }

    /// Creates a new local reference for a rooted [`GcObject`] in the top frame.
    pub(crate) fn add_gc(&mut self, gc_obj: GcObject) -> jobject {
        let start = self.frames.last().map_or(0, |f| f.start);
        // Reuse any tombstoned slot inside the active top frame to avoid unbounded growth in loops.
        let free_offset = self
            .slots
            .get(start..)
            .and_then(|slice| slice.iter().position(|slot| slot.object.is_none()));
        let generation = self.alloc_generation();
        if let Some(offset) = free_offset
            && let Some(slot) = self.slots.get_mut(start + offset)
        {
            slot.generation = generation;
            slot.object = Some(gc_obj);
            return encode_handle(RefKind::Local, start + offset, generation);
        }
        let index = self.slots.len();
        if index > INDEX_MASK || self.slots.try_reserve(1).is_err() {
            return null_mut();
        }
        self.slots.push(LocalSlot {
            object: Some(gc_obj),
            generation,
        });
        encode_handle(RefKind::Local, index, generation)
    }

    /// Looks up a live local reference handle.
    #[must_use]
    pub(crate) fn get(&self, handle: jobject) -> Option<GcObject> {
        let decoded = decode_handle(handle)?;
        if decoded.kind != RefKind::Local {
            return None;
        }
        let slot = self.slots.get(decoded.index)?;
        if slot.generation != decoded.generation {
            return None;
        }
        slot.object.as_ref().map(GcObject::rooted_clone)
    }

    /// Returns `true` if `handle` is currently a valid live local reference in this table.
    #[must_use]
    pub(crate) fn is_valid(&self, handle: jobject) -> bool {
        let Some(decoded) = decode_handle(handle) else {
            return false;
        };
        if decoded.kind != RefKind::Local {
            return false;
        }
        self.slots
            .get(decoded.index)
            .is_some_and(|slot| slot.generation == decoded.generation && slot.object.is_some())
    }

    /// Deletes a local reference (clearing its slot and bumping generation).
    /// Returns `true` if the handle existed and was removed.
    pub(crate) fn delete(&mut self, handle: jobject) -> bool {
        let Some(decoded) = decode_handle(handle) else {
            return false;
        };
        if decoded.kind != RefKind::Local {
            return false;
        }
        if let Some(slot) = self.slots.get_mut(decoded.index)
            && slot.generation == decoded.generation
            && slot.object.is_some()
        {
            slot.object = None;
            slot.generation = next_gen(slot.generation);
            return true;
        }
        false
    }

    /// Pops the top user local reference frame (`PopLocalFrame`), dropping all local references
    /// allocated in it.
    ///
    /// If `preserved` is `Some(gc_obj)`, re-registers it as a fresh local ref in the parent frame
    /// and returns that handle. Never pops or clears a native-call boundary / root frame.
    pub(crate) fn pop_frame(&mut self, preserved: Option<GcObject>) -> jobject {
        if self.frames.last().is_some_and(|frame| !frame.is_boundary)
            && let Some(frame) = self.frames.pop()
        {
            self.slots.truncate(frame.start);
        }
        match preserved {
            Some(gc_obj) => self.add_gc(gc_obj),
            None => null_mut(),
        }
    }

    /// Unwinds any unpopped user frames and pops the topmost native-call boundary frame (used when
    /// a re-entrant `NativeCallEnvGuard` exits).
    pub(crate) fn pop_native_boundary_frame(&mut self) {
        while self.frames.len() > 1 {
            let Some(frame) = self.frames.pop() else {
                break;
            };
            self.slots.truncate(frame.start);
            if frame.is_boundary {
                break;
            }
        }
    }

    /// Clears all local references when detaching or destroying a thread's `JNIEnv`.
    pub(crate) fn clear(&mut self) {
        self.slots.clear();
        self.frames.truncate(1);
    }
}

#[derive(Debug)]
struct GlobalSlot {
    object: Option<GcObject>,
    generation: u32,
}

/// Per-VM table of strong JNI global references.
#[derive(Debug, Default)]
pub(crate) struct GlobalRefTable {
    inner: RwLock<GlobalRefTableInner>,
}

#[derive(Debug, Default)]
struct GlobalRefTableInner {
    slots: Vec<GlobalSlot>,
    free: Vec<usize>,
}

impl GlobalRefTable {
    /// Creates a new global reference for `gc_obj`.
    pub(crate) fn add(&self, gc_obj: GcObject) -> jobject {
        let mut inner = self.inner.write();
        if let Some(index) = inner.free.pop()
            && let Some(slot) = inner.slots.get_mut(index)
        {
            slot.generation = next_gen(slot.generation);
            slot.object = Some(gc_obj);
            return encode_handle(RefKind::Global, index, slot.generation);
        }
        let index = inner.slots.len();
        if index > INDEX_MASK || inner.slots.try_reserve(1).is_err() {
            return null_mut();
        }
        let generation = 1u32;
        inner.slots.push(GlobalSlot {
            object: Some(gc_obj),
            generation,
        });
        encode_handle(RefKind::Global, index, generation)
    }

    /// Resolves a live global reference.
    #[must_use]
    pub(crate) fn get(&self, handle: jobject) -> Option<GcObject> {
        let decoded = decode_handle(handle)?;
        if decoded.kind != RefKind::Global {
            return None;
        }
        let inner = self.inner.read();
        let slot = inner.slots.get(decoded.index)?;
        if slot.generation != decoded.generation {
            return None;
        }
        slot.object.as_ref().map(GcObject::rooted_clone)
    }

    /// Returns `true` if `handle` is currently a live global reference.
    #[must_use]
    pub(crate) fn is_valid(&self, handle: jobject) -> bool {
        let Some(decoded) = decode_handle(handle) else {
            return false;
        };
        if decoded.kind != RefKind::Global {
            return false;
        }
        let inner = self.inner.read();
        inner
            .slots
            .get(decoded.index)
            .is_some_and(|slot| slot.generation == decoded.generation && slot.object.is_some())
    }

    /// Deletes a global reference, returning `true` if it was live.
    pub(crate) fn delete(&self, handle: jobject) -> bool {
        let Some(decoded) = decode_handle(handle) else {
            return false;
        };
        if decoded.kind != RefKind::Global {
            return false;
        }
        let mut inner = self.inner.write();
        if let Some(slot) = inner.slots.get_mut(decoded.index)
            && slot.generation == decoded.generation
            && slot.object.is_some()
        {
            slot.object = None;
            slot.generation = next_gen(slot.generation);
            inner.free.push(decoded.index);
            return true;
        }
        false
    }

    /// Releases all global references during VM shutdown.
    pub(crate) fn clear(&self) {
        let mut inner = self.inner.write();
        inner.slots.clear();
        inner.free.clear();
    }
}

#[derive(Debug)]
struct WeakGlobalSlot {
    weak: Option<GcObjectWeak>,
    generation: u32,
}

/// Per-VM table of GC-integrated weak global references (`jweak`).
#[derive(Debug, Default)]
pub(crate) struct WeakGlobalRefTable {
    inner: RwLock<WeakGlobalRefTableInner>,
}

#[derive(Debug, Default)]
struct WeakGlobalRefTableInner {
    slots: Vec<WeakGlobalSlot>,
    free: Vec<usize>,
}

impl WeakGlobalRefTable {
    /// Creates a new weak global reference for `gc_obj`.
    ///
    /// Per the JNI specification, weak global references are functionally weaker than soft/weak
    /// references and finalization: they remain upgradeable until finalization has completed
    /// (phantom-strength clearing), matching [`ReferenceKind::Phantom`].
    pub(crate) fn add(&self, gc_obj: &GcObject) -> jobject {
        let weak = GcObjectWeak::new(gc_obj, ReferenceKind::Phantom);
        let mut inner = self.inner.write();
        if let Some(index) = inner.free.pop()
            && let Some(slot) = inner.slots.get_mut(index)
        {
            slot.generation = next_gen(slot.generation);
            slot.weak = Some(weak);
            return encode_handle(RefKind::WeakGlobal, index, slot.generation);
        }
        let index = inner.slots.len();
        if index > INDEX_MASK || inner.slots.try_reserve(1).is_err() {
            return null_mut();
        }
        let generation = 1u32;
        inner.slots.push(WeakGlobalSlot {
            weak: Some(weak),
            generation,
        });
        encode_handle(RefKind::WeakGlobal, index, generation)
    }

    /// Attempts to upgrade a live weak global reference into a rooted [`GcObject`].
    /// Returns `None` if the handle is invalid OR if the referent has been garbage-collected.
    #[must_use]
    pub(crate) fn upgrade(&self, handle: jobject) -> Option<GcObject> {
        let decoded = decode_handle(handle)?;
        if decoded.kind != RefKind::WeakGlobal {
            return None;
        }
        let inner = self.inner.read();
        let slot = inner.slots.get(decoded.index)?;
        if slot.generation != decoded.generation {
            return None;
        }
        slot.weak.as_ref().and_then(GcObjectWeak::upgrade)
    }

    /// Returns a cloned [`GcObjectWeak`] handle without upgrading or resurrecting its referent.
    /// Returns `None` if `handle` is not a valid allocated weak global reference.
    #[must_use]
    pub(crate) fn get_weak(&self, handle: jobject) -> Option<GcObjectWeak> {
        let decoded = decode_handle(handle)?;
        if decoded.kind != RefKind::WeakGlobal {
            return None;
        }
        let inner = self.inner.read();
        let slot = inner.slots.get(decoded.index)?;
        if slot.generation != decoded.generation {
            return None;
        }
        slot.weak.clone()
    }

    /// Returns `true` if `handle` is an allocated weak global reference (even if its referent was
    /// already reclaimed by the GC).
    #[must_use]
    pub(crate) fn is_valid(&self, handle: jobject) -> bool {
        let Some(decoded) = decode_handle(handle) else {
            return false;
        };
        if decoded.kind != RefKind::WeakGlobal {
            return false;
        }
        let inner = self.inner.read();
        inner
            .slots
            .get(decoded.index)
            .is_some_and(|slot| slot.generation == decoded.generation && slot.weak.is_some())
    }

    /// Deletes a weak global reference, returning `true` if it was allocated.
    pub(crate) fn delete(&self, handle: jobject) -> bool {
        let Some(decoded) = decode_handle(handle) else {
            return false;
        };
        if decoded.kind != RefKind::WeakGlobal {
            return false;
        }
        let mut inner = self.inner.write();
        if let Some(slot) = inner.slots.get_mut(decoded.index)
            && slot.generation == decoded.generation
            && slot.weak.is_some()
        {
            if let Some(weak) = slot.weak.take() {
                weak.clear();
            }
            slot.generation = next_gen(slot.generation);
            inner.free.push(decoded.index);
            return true;
        }
        false
    }

    /// Releases all weak global references during VM shutdown.
    pub(crate) fn clear(&self) {
        let mut inner = self.inner.write();
        for slot in &mut inner.slots {
            if let Some(weak) = slot.weak.take() {
                weak.clear();
            }
        }
        inner.slots.clear();
        inner.free.clear();
    }
}

/// Classifies `handle` across the calling thread's local table and the VM's global/weak tables.
#[must_use]
pub(crate) fn classify_ref(
    local: &LocalRefTable,
    global: &GlobalRefTable,
    weak: &WeakGlobalRefTable,
    handle: jobject,
) -> JObjectRefType {
    let Some(decoded) = decode_handle(handle) else {
        return JObjectRefType::Invalid;
    };
    match decoded.kind {
        RefKind::Local if local.is_valid(handle) => JObjectRefType::Local,
        RefKind::Global if global.is_valid(handle) => JObjectRefType::Global,
        RefKind::WeakGlobal if weak.is_valid(handle) => JObjectRefType::WeakGlobal,
        _ => JObjectRefType::Invalid,
    }
}

/// Non-resurrecting resolved identity of a JNI object handle for `IsSameObject`.
pub(crate) enum RefIdentity {
    Null,
    Strong(GcObject),
    Weak(GcObjectWeak),
}

/// Resolves any JNI handle without resurrecting weak global referents during concurrent marking.
#[must_use]
pub(crate) fn resolve_identity(
    local: &LocalRefTable,
    global: &GlobalRefTable,
    weak: &WeakGlobalRefTable,
    handle: jobject,
) -> RefIdentity {
    let Some(decoded) = decode_handle(handle) else {
        return RefIdentity::Null;
    };
    match decoded.kind {
        RefKind::Local => local
            .get(handle)
            .map_or(RefIdentity::Null, RefIdentity::Strong),
        RefKind::Global => global
            .get(handle)
            .map_or(RefIdentity::Null, RefIdentity::Strong),
        RefKind::WeakGlobal => weak
            .get_weak(handle)
            .map_or(RefIdentity::Null, RefIdentity::Weak),
    }
}

/// Resolves any valid JNI reference (`Local`, `Global`, or live `WeakGlobal`) into a rooted
/// [`GcObject`], returning `None` for `NULL`, invalid handles, or cleared weak globals.
#[must_use]
pub(crate) fn resolve_ref(
    local: &LocalRefTable,
    global: &GlobalRefTable,
    weak: &WeakGlobalRefTable,
    handle: jobject,
) -> Option<GcObject> {
    let decoded = decode_handle(handle)?;
    match decoded.kind {
        RefKind::Local => local.get(handle),
        RefKind::Global => global.get(handle),
        RefKind::WeakGlobal => weak.upgrade(handle),
    }
}

/// Exercises JNI handle decoding and local/global/weak reference table operations on arbitrary
/// fuzzer bytes, returning `true` if all internal invariants hold.
#[must_use]
pub(crate) fn fuzz_reference_handles(data: &[u8]) -> bool {
    let mut local = LocalRefTable::new();
    let global = GlobalRefTable::default();
    let weak = WeakGlobalRefTable::default();

    let mut rest = data;
    let mut steps = 0usize;
    while !rest.is_empty() && steps < 256 {
        let Some((&op, tail)) = rest.split_first() else {
            break;
        };
        rest = tail;
        steps += 1;

        match op % 8 {
            0 => {
                // Probe arbitrary pointer bit pattern against decode/classify/resolve/delete.
                let mut raw_bytes = [0u8; 8];
                let take = rest.len().min(8);
                if let (Some(dst), Some(src)) = (raw_bytes.get_mut(..take), rest.get(..take)) {
                    dst.copy_from_slice(src);
                }
                rest = rest.get(take..).unwrap_or_default();
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "handle bit pattern truncates naturally to pointer width"
                )]
                let addr = u64::from_le_bytes(raw_bytes) as usize;
                let handle = std::ptr::without_provenance_mut::<c_void>(addr);
                let _ = decode_handle(handle);
                if classify_ref(&local, &global, &weak, handle) != JObjectRefType::Invalid {
                    return false;
                }
                if resolve_ref(&local, &global, &weak, handle).is_some() {
                    return false;
                }
                if local.delete(handle) || global.delete(handle) || weak.delete(handle) {
                    return false;
                }
            }
            1 => {
                let cap = rest.first().map_or(0, |&b| usize::from(b));
                rest = rest.get(1..).unwrap_or_default();
                let _ = local.push_frame(cap);
            }
            2 => {
                let _ = local.pop_frame(None);
            }
            3 => {
                let cap = rest.first().map_or(0, |&b| usize::from(b));
                rest = rest.get(1..).unwrap_or_default();
                let _ = local.ensure_capacity(cap);
            }
            4 => {
                let _ = local.top_frame_count();
            }
            5 => {
                local.clear();
            }
            6 => {
                // Stress-test extreme capacity rejection without panicking on OOM.
                if local.push_frame(usize::MAX / 2) {
                    return false;
                }
            }
            _ => {
                global.clear();
                weak.clear();
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;

    #[test]
    fn reference_tables_handle_invalid_handles_and_edge_cases() {
        let mut local = LocalRefTable::default();
        let global = GlobalRefTable::default();
        let weak = WeakGlobalRefTable::default();

        // Null and malformed handles (tag bits = 0 / non-matching kind).
        assert!(decode_handle(null_mut()).is_none());
        let bad_tag = std::ptr::without_provenance_mut::<c_void>(0x1000);
        assert!(decode_handle(bad_tag).is_none());
        assert_eq!(
            classify_ref(&local, &global, &weak, bad_tag),
            JObjectRefType::Invalid
        );
        assert!(resolve_ref(&local, &global, &weak, bad_tag).is_none());

        // Synthetic handles with valid tags but out-of-range indices.
        let fake_local = encode_handle(RefKind::Local, 99, 1);
        let fake_global = encode_handle(RefKind::Global, 99, 1);
        let fake_weak = encode_handle(RefKind::WeakGlobal, 99, 1);

        assert!(!local.is_valid(fake_local));
        assert!(!local.is_valid(fake_global));
        assert!(!local.delete(fake_local));
        assert!(!local.delete(fake_global));
        assert!(local.get(fake_local).is_none());

        assert!(!global.is_valid(fake_global));
        assert!(!global.is_valid(fake_local));
        assert!(!global.delete(fake_global));
        assert!(!global.delete(fake_local));
        assert!(global.get(fake_global).is_none());

        assert!(!weak.is_valid(fake_weak));
        assert!(!weak.is_valid(fake_local));
        assert!(!weak.delete(fake_weak));
        assert!(!weak.delete(fake_local));
        assert!(weak.upgrade(fake_weak).is_none());

        assert_eq!(
            classify_ref(&local, &global, &weak, fake_local),
            JObjectRefType::Invalid
        );
        assert_eq!(
            classify_ref(&local, &global, &weak, fake_global),
            JObjectRefType::Invalid
        );
        assert_eq!(
            classify_ref(&local, &global, &weak, fake_weak),
            JObjectRefType::Invalid
        );

        // `ensure_capacity` increases capacity, `push_frame` rejects OOM capacities cleanly,
        // and `pop_frame` on root frame is a safe no-op.
        assert!(local.ensure_capacity(64));
        assert!(local.top_frame_count().1 >= 64);
        assert!(!local.can_pop_user_frame());
        assert!(local.pop_frame(None).is_null());
        assert!(local.push_frame(8));
        assert!(!local.push_frame(usize::MAX / 2));
        assert!(local.can_pop_user_frame());
        assert!(local.pop_frame(None).is_null());
        assert!(!local.can_pop_user_frame());
        assert!(fuzz_reference_handles(&[0, 1, 2, 3, 4, 5, 6, 7, 0xFF]));

        // Generation counter wraps within `1..=GEN_MASK` (crucial on 32-bit where GEN_BITS == 10).
        assert_eq!(next_gen(GEN_MASK), 1);
        assert_eq!(next_gen(0), 1);
        assert_eq!(next_gen(1), 2);
        let encoded_max = encode_handle(RefKind::Local, 0, GEN_MASK);
        let decoded_max = decode_handle(encoded_max).expect("decoded max gen");
        assert_eq!(decoded_max.generation, GEN_MASK);

        // Distinct `LocalRefTable` instances start at different generation seeds so handles
        // cannot trivially collide across threads.
        let t1 = LocalRefTable::new();
        let t2 = LocalRefTable::new();
        assert_ne!(t1.next_generation, t2.next_generation);

        // Native boundary frames cannot be popped by user `pop_frame`, and `pop_native_boundary_frame`
        // unwinds leaked user frames cleanly down to the outer boundary.
        let mut bounded = LocalRefTable::new();
        assert!(bounded.push_native_boundary_frame(16));
        assert_eq!(bounded.frame_depth(), 2);
        assert!(!bounded.can_pop_user_frame());
        assert!(bounded.pop_frame(None).is_null());
        assert_eq!(bounded.frame_depth(), 2);
        assert!(bounded.push_frame(8));
        assert!(bounded.can_pop_user_frame());
        assert_eq!(bounded.frame_depth(), 3);
        bounded.pop_native_boundary_frame();
        assert_eq!(bounded.frame_depth(), 1);
    }

    #[tokio::test]
    async fn reference_tables_slot_reuse_and_weak_gc_cleanup() -> crate::Result<()> {
        let vm = crate::VM::new(
            crate::ConfigurationBuilder::default()
                .interpreted(true)
                .build()?,
        )
        .await?;
        let gc = vm.garbage_collector();
        let mk_obj = || -> crate::Result<GcObject> {
            let val = Value::new_object(gc, ristretto_classloader::Reference::from(vec![1i32]));
            let Value::Object(Some(obj)) = val else {
                return Err(crate::Error::InternalError("expected gc object".to_owned()));
            };
            Ok(obj)
        };

        // WeakGlobalRefTable slot allocation, delete, slot reuse, upgrade, and clear.
        let weak = WeakGlobalRefTable::default();
        let o1 = mk_obj()?;
        let o2 = mk_obj()?;
        let w1 = weak.add(&o1);
        assert!(weak.is_valid(w1));
        assert!(weak.upgrade(w1).is_some());
        assert!(weak.delete(w1));
        assert!(!weak.is_valid(w1));
        assert!(weak.upgrade(w1).is_none());
        // Reuse freed slot.
        let w2 = weak.add(&o2);
        assert!(weak.is_valid(w2));
        assert_ne!(w1, w2);
        weak.clear();
        assert!(!weak.is_valid(w2));

        // GlobalRefTable slot allocation, delete, slot reuse, clear.
        let global = GlobalRefTable::default();
        let g1 = global.add(o1.clone());
        assert!(global.is_valid(g1));
        assert!(global.get(g1).is_some());
        assert!(global.delete(g1));
        assert!(!global.is_valid(g1));
        let g2 = global.add(o2.clone());
        assert!(global.is_valid(g2));
        assert_ne!(g1, g2);
        global.clear();
        assert!(!global.is_valid(g2));

        // LocalRefTable delete, reuse, and pop_frame preserving result.
        let mut local = LocalRefTable::new();
        assert!(local.push_frame(4));
        let l1 = local.add(&Value::Object(Some(o1.clone())));
        let l2 = local.add(&Value::Object(Some(o2)));
        assert!(local.delete(l1));
        assert!(!local.is_valid(l1));
        assert!(local.get(l1).is_none());
        let preserved = local.pop_frame(Some(o1));
        assert!(!preserved.is_null());
        assert!(!local.is_valid(l2));
        assert!(local.is_valid(preserved));
        local.clear();
        assert!(!local.is_valid(preserved));

        // Cover `LocalRefTable::default()`, `frame_depth()`, invalid handle deletes, and
        // `fuzz_reference_handles` across all 8 opcodes!
        let mut def_local = LocalRefTable::default();
        assert_eq!(def_local.frame_depth(), 1);
        assert!(!def_local.delete(null_mut()));
        assert!(!global.delete(null_mut()));
        assert!(!weak.delete(null_mut()));
        assert!(!def_local.ensure_capacity(usize::MAX));
        assert!(def_local.ensure_capacity(16));
        let fuzz_input: Vec<u8> = (0u8..=255).collect();
        assert!(fuzz_reference_handles(&fuzz_input));
        Ok(())
    }
}
