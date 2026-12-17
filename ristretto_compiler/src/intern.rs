//! High-performance, thread-safe string interner for compiler identifiers, class names, and descriptors.
//!
//! # Allocation Lifetime
//!
//! Strings inserted into the global [`Symbol`] table are intentionally leaked for the lifetime of
//! the process (via `Box::leak`) so that [`Symbol::as_str`] can return a `&'static str` in
//! lock-free `O(1)` time without reference counting or arena lifetimes. Because interned strings
//! are never reclaimed, long-lived callers (such as LSP workspaces) should **not** call
//! [`Symbol::intern`] on transient, half-typed, or unvalidated tokens—prefer [`Symbol::lookup`]
//! for read-only membership checks and borrowed `&str` or owned `Box<str>` for ephemeral data.

use ahash::RandomState;
use hashbrown::HashTable;
use indexmap::IndexSet;
use parking_lot::RwLock;
use std::cell::Cell;
use std::fmt::{self, Debug, Display, Formatter};
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// Leaf chunk size = 4,096 strings (`2^12`).
const CHUNK_BITS: usize = 12;
/// Level-1 directory size = 1,024 chunks (`2^10`).
const L1_BITS: usize = 10;
/// Level-0 directory size = 1,024 L1 directories (`2^10`).
/// Total capacity = `2^(10 + 10 + 12) = 2^32` symbols (the full [`Symbol`] `u32` address space),
/// allocated lazily on demand in 100% safe Rust with lock-free `O(1)` reads.
const L0_BITS: usize = 10;
/// Number of independent hash-table shards for concurrent interning (power of 2).
const SHARDS: usize = 128;
const SHARD_MASK: usize = SHARDS - 1;
/// Size of the per-thread direct-mapped L1 symbol lookup cache (power of 2).
const TLS_CACHE_SIZE: usize = 1024;
const TLS_CACHE_MASK: u64 = (TLS_CACHE_SIZE as u64) - 1;

type TlsCacheSlot = Cell<(u64, &'static str, Symbol)>;

thread_local! {
    /// Zero-lock thread-local direct-mapped cache `(hash, &'static str, Symbol)` eliminating
    /// cross-core `RwLock` cache-line bouncing on hot identifiers and descriptors.
    static TLS_CACHE: Box<[TlsCacheSlot]> = std::iter::repeat_with(|| {
        Cell::new((0u64, "", Symbol::EMPTY))
    })
    .take(TLS_CACHE_SIZE)
    .collect::<Vec<_>>()
    .into_boxed_slice();
}

/// Well-known pre-interned strings stored at fixed [`Symbol`] slots (`0..PREINTERNED.len()`).
const PREINTERNED: &[&str] = &[
    "",                                // 0: EMPTY
    "java/lang/Object",                // 1: OBJECT
    "java/lang/String",                // 2: STRING
    "java/lang/Class",                 // 3: CLASS
    "java/lang/Throwable",             // 4: THROWABLE
    "java/lang/RuntimeException",      // 5: RUNTIME_EXCEPTION
    "java/lang/Error",                 // 6: JAVA_ERROR
    "java/lang/Cloneable",             // 7: CLONEABLE
    "java/io/Serializable",            // 8: SERIALIZABLE
    "<init>",                          // 9: INIT
    "<clinit>",                        // 10: CLINIT
    "java/lang/Boolean",               // 11: BOOLEAN_WRAPPER
    "java/lang/Byte",                  // 12: BYTE_WRAPPER
    "java/lang/Short",                 // 13: SHORT_WRAPPER
    "java/lang/Character",             // 14: CHARACTER_WRAPPER
    "java/lang/Integer",               // 15: INTEGER_WRAPPER
    "java/lang/Long",                  // 16: LONG_WRAPPER
    "java/lang/Float",                 // 17: FLOAT_WRAPPER
    "java/lang/Double",                // 18: DOUBLE_WRAPPER
    "java/lang/Void",                  // 19: VOID_WRAPPER
    "__method_tv__",                   // 20: METHOD_TYPE_VAR_TAG
    "java/lang/Enum",                  // 21: ENUM
    "java/lang/Record",                // 22: RECORD
    "java/lang/annotation/Annotation", // 23: ANNOTATION
    "java/lang/Iterable",              // 24: ITERABLE
    "java/lang/AutoCloseable",         // 25: AUTO_CLOSEABLE
];

/// Error returned when a fixed-width [`RadixInterner`] reaches its maximum representable capacity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct InternerExhausted {
    capacity: u64,
}

type SymbolChunk = Box<[OnceLock<&'static str>]>;
type L1Directory = Box<[OnceLock<SymbolChunk>]>;
type ShardTable = RwLock<HashTable<(&'static str, Symbol)>>;

/// Two-level lazy radix table with 128 independent hash-table shards storing interned static
/// strings with lock-free `O(1)` lookup by ID and contention-free parallel insertion.
///
/// Parameterized by bit widths so unit tests can exhaust a tiny table (e.g. `2+2+2 = 64` slots)
/// without allocating gigabytes of memory.
struct RadixInterner<const L0_B: usize, const L1_B: usize, const CHUNK_B: usize> {
    hasher: RandomState,
    shards: Box<[ShardTable]>,
    dir: Box<[OnceLock<L1Directory>]>,
    next_id: AtomicU64,
}

impl<const L0_B: usize, const L1_B: usize, const CHUNK_B: usize>
    RadixInterner<L0_B, L1_B, CHUNK_B>
{
    const CHUNK_SIZE: usize = 1usize << CHUNK_B;
    const CHUNK_MASK: usize = Self::CHUNK_SIZE - 1;
    const L1_SIZE: usize = 1usize << L1_B;
    const L1_MASK: usize = Self::L1_SIZE - 1;
    const L0_SIZE: usize = 1usize << L0_B;
    const L0_SHIFT: usize = L1_B + CHUNK_B;
    const CAPACITY: u64 = 1u64 << (L0_B + L1_B + CHUNK_B);

    fn new_chunk() -> SymbolChunk {
        std::iter::repeat_with(OnceLock::new)
            .take(Self::CHUNK_SIZE)
            .collect::<Vec<_>>()
            .into_boxed_slice()
    }

    fn new_l1() -> L1Directory {
        std::iter::repeat_with(OnceLock::new)
            .take(Self::L1_SIZE)
            .collect::<Vec<_>>()
            .into_boxed_slice()
    }

    fn new(initial_capacity: usize, preinterned: &[&'static str]) -> Self {
        let per_shard = (initial_capacity / SHARDS).max(4);
        let shards: Box<[ShardTable]> =
            std::iter::repeat_with(|| RwLock::new(HashTable::with_capacity(per_shard)))
                .take(SHARDS)
                .collect::<Vec<_>>()
                .into_boxed_slice();
        let dir: Box<[OnceLock<L1Directory>]> = std::iter::repeat_with(OnceLock::new)
            .take(Self::L0_SIZE)
            .collect::<Vec<_>>()
            .into_boxed_slice();

        let table = Self {
            hasher: RandomState::new(),
            shards,
            dir,
            next_id: AtomicU64::new(0),
        };
        for (idx, &s) in preinterned.iter().enumerate() {
            let Ok(id_u32) = u32::try_from(idx) else {
                break;
            };
            let sym = Symbol(id_u32);
            let l0_idx = idx >> Self::L0_SHIFT;
            let l1_idx = (idx >> CHUNK_B) & Self::L1_MASK;
            let slot_idx = idx & Self::CHUNK_MASK;
            if let Some(l0_slot) = table.dir.get(l0_idx) {
                let l1 = l0_slot.get_or_init(Self::new_l1);
                if let Some(l1_slot) = l1.get(l1_idx) {
                    let chunk = l1_slot.get_or_init(Self::new_chunk);
                    if let Some(cell) = chunk.get(slot_idx) {
                        let _ = cell.set(s);
                    }
                }
            }
            if !s.is_empty() {
                let hash = table.hasher.hash_one(s);
                let shard_idx = Self::shard_index(hash);
                if let Some(shard) = table.shards.get(shard_idx) {
                    let hasher = &table.hasher;
                    shard
                        .write()
                        .insert_unique(hash, (s, sym), |&(k, _)| hasher.hash_one(k));
                }
            }
        }
        table
            .next_id
            .store(preinterned.len() as u64, Ordering::Release);
        table
    }

    #[inline]
    fn shard_index(hash: u64) -> usize {
        usize::try_from((hash >> 32) & (SHARD_MASK as u64)).unwrap_or(0)
    }

    #[cfg(test)]
    fn try_intern(&self, value: &str) -> Result<Symbol, InternerExhausted> {
        if value.is_empty() {
            return Ok(Symbol::EMPTY);
        }
        let hash = self.hasher.hash_one(value);
        self.try_intern_hashed(value, hash).map(|(_, sym)| sym)
    }

    #[inline]
    fn lookup_hashed(&self, value: &str, hash: u64) -> Option<(&'static str, Symbol)> {
        let shard = self.shards.get(Self::shard_index(hash))?.read();
        shard.find(hash, |&(k, _)| k == value).copied()
    }

    fn try_intern_hashed(
        &self,
        value: &str,
        hash: u64,
    ) -> Result<(&'static str, Symbol), InternerExhausted> {
        let shard_idx = Self::shard_index(hash);
        if let Some(shard) = self.shards.get(shard_idx)
            && let Some(&entry) = shard.read().find(hash, |&(k, _)| k == value)
        {
            return Ok(entry);
        }
        self.try_intern_slow(value, hash, shard_idx)
    }

    #[cold]
    fn try_intern_slow(
        &self,
        value: &str,
        hash: u64,
        shard_idx: usize,
    ) -> Result<(&'static str, Symbol), InternerExhausted> {
        let Some(shard_lock) = self.shards.get(shard_idx) else {
            return Err(InternerExhausted {
                capacity: Self::CAPACITY,
            });
        };
        let mut shard = shard_lock.write();
        if let Some(&entry) = shard.find(hash, |&(k, _)| k == value) {
            return Ok(entry);
        }
        let raw_id = loop {
            let cur = self.next_id.load(Ordering::Acquire);
            if cur >= Self::CAPACITY || cur > u64::from(u32::MAX) {
                return Err(InternerExhausted {
                    capacity: Self::CAPACITY.min(u64::from(u32::MAX) + 1),
                });
            }
            if self
                .next_id
                .compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                break cur;
            }
        };
        let id_u32 = u32::try_from(raw_id).map_err(|_| InternerExhausted {
            capacity: Self::CAPACITY,
        })?;
        let idx = id_u32 as usize;
        let l0_idx = idx >> Self::L0_SHIFT;
        let l1_idx = (idx >> CHUNK_B) & Self::L1_MASK;
        let slot_idx = idx & Self::CHUNK_MASK;
        let Some(l0_cell) = self.dir.get(l0_idx) else {
            return Err(InternerExhausted {
                capacity: Self::CAPACITY,
            });
        };
        let l1 = l0_cell.get_or_init(Self::new_l1);
        let Some(l1_cell) = l1.get(l1_idx) else {
            return Err(InternerExhausted {
                capacity: Self::CAPACITY,
            });
        };
        let chunk = l1_cell.get_or_init(Self::new_chunk);
        let leaked: &'static str = Box::leak(value.to_owned().into_boxed_str());
        if let Some(slot) = chunk.get(slot_idx) {
            let _ = slot.set(leaked);
        }
        let sym = Symbol(id_u32);
        let hasher = &self.hasher;
        shard.insert_unique(hash, (leaked, sym), |&(k, _)| hasher.hash_one(k));
        Ok((leaked, sym))
    }

    #[inline]
    fn get_str(&self, sym: Symbol) -> Option<&'static str> {
        let idx = sym.0 as usize;
        let l0_idx = idx >> Self::L0_SHIFT;
        let l1_idx = (idx >> CHUNK_B) & Self::L1_MASK;
        let slot_idx = idx & Self::CHUNK_MASK;
        self.dir
            .get(l0_idx)
            .and_then(OnceLock::get)
            .and_then(|l1| l1.get(l1_idx))
            .and_then(OnceLock::get)
            .and_then(|chunk| chunk.get(slot_idx))
            .and_then(OnceLock::get)
            .copied()
    }
}

type GlobalInterner = RadixInterner<L0_BITS, L1_BITS, CHUNK_BITS>;

fn global_interner() -> &'static GlobalInterner {
    static GLOBAL: OnceLock<GlobalInterner> = OnceLock::new();
    GLOBAL.get_or_init(|| GlobalInterner::new(4096, PREINTERNED))
}

/// Interned string handle (`Copy`, 4 bytes, `O(1)` equality, hashing, and lock-free resolution).
#[derive(Clone, Copy, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Symbol(pub u32);

impl Symbol {
    /// Empty string `""` (always pre-interned at index `0`).
    pub const EMPTY: Self = Self(0);
    /// `"java/lang/Object"`
    pub const OBJECT: Self = Self(1);
    /// `"java/lang/String"`
    pub const STRING: Self = Self(2);
    /// `"java/lang/Class"`
    pub const CLASS: Self = Self(3);
    /// `"java/lang/Throwable"`
    pub const THROWABLE: Self = Self(4);
    /// `"java/lang/RuntimeException"`
    pub const RUNTIME_EXCEPTION: Self = Self(5);
    /// `"java/lang/Error"`
    pub const JAVA_ERROR: Self = Self(6);
    /// `"java/lang/Cloneable"`
    pub const CLONEABLE: Self = Self(7);
    /// `"java/io/Serializable"`
    pub const SERIALIZABLE: Self = Self(8);
    /// `"<init>"`
    pub const INIT: Self = Self(9);
    /// `"<clinit>"`
    pub const CLINIT: Self = Self(10);
    /// `"java/lang/Boolean"`
    pub const BOOLEAN_WRAPPER: Self = Self(11);
    /// `"java/lang/Byte"`
    pub const BYTE_WRAPPER: Self = Self(12);
    /// `"java/lang/Short"`
    pub const SHORT_WRAPPER: Self = Self(13);
    /// `"java/lang/Character"`
    pub const CHARACTER_WRAPPER: Self = Self(14);
    /// `"java/lang/Integer"`
    pub const INTEGER_WRAPPER: Self = Self(15);
    /// `"java/lang/Long"`
    pub const LONG_WRAPPER: Self = Self(16);
    /// `"java/lang/Float"`
    pub const FLOAT_WRAPPER: Self = Self(17);
    /// `"java/lang/Double"`
    pub const DOUBLE_WRAPPER: Self = Self(18);
    /// `"java/lang/Void"`
    pub const VOID_WRAPPER: Self = Self(19);
    /// `"__method_tv__"` (synthetic owner marker for method-scoped type variables).
    pub const METHOD_TYPE_VAR_TAG: Self = Self(20);
    /// `"java/lang/Enum"`
    pub const ENUM: Self = Self(21);
    /// `"java/lang/Record"`
    pub const RECORD: Self = Self(22);
    /// `"java/lang/annotation/Annotation"`
    pub const ANNOTATION: Self = Self(23);
    /// `"java/lang/Iterable"`
    pub const ITERABLE: Self = Self(24);
    /// `"java/lang/AutoCloseable"`
    pub const AUTO_CLOSEABLE: Self = Self(25);

    /// Return the underlying dense index.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// Return `true` if this symbol is the empty string `""`.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Intern `value` in the global compiler string table and return its [`Symbol`].
    ///
    /// Newly interned strings are stored for the lifetime of the process so [`Self::as_str`]
    /// remains lock-free `O(1)`. For read-only probes or transient tokens (e.g., incremental LSP
    /// edits), prefer [`Self::lookup`] or non-interned string slices to avoid unbounded memory
    /// growth.
    ///
    /// # Panics
    ///
    /// Panics if the `2^32` symbol address space is exhausted instead of silently returning
    /// [`Symbol::EMPTY`] and corrupting subsequent compilations.
    #[must_use]
    #[expect(
        clippy::panic,
        reason = "exhausting the 2^32 global symbol space must abort rather than corrupt symbols"
    )]
    pub fn intern(value: &str) -> Self {
        if value.is_empty() {
            return Self::EMPTY;
        }
        let table = global_interner();
        let hash = table.hasher.hash_one(value);
        let tls_idx = usize::try_from(hash & TLS_CACHE_MASK).unwrap_or(0);
        if let Ok(Some(sym)) = TLS_CACHE.try_with(|cache| {
            let cell = cache.get(tls_idx)?;
            let (h, s, sym) = cell.get();
            (h == hash && s == value).then_some(sym)
        }) {
            return sym;
        }
        match table.try_intern_hashed(value, hash) {
            Ok((interned, sym)) => {
                let _ = TLS_CACHE.try_with(|cache| {
                    if let Some(cell) = cache.get(tls_idx) {
                        cell.set((hash, interned, sym));
                    }
                });
                sym
            }
            Err(err) => panic!(
                "global symbol interner exhausted (capacity {} exceeded); cannot intern additional symbols safely",
                err.capacity
            ),
        }
    }

    /// Look up an already-interned string without inserting it into the global table.
    #[must_use]
    pub fn lookup(value: &str) -> Option<Self> {
        if value.is_empty() {
            return Some(Self::EMPTY);
        }
        let table = global_interner();
        let hash = table.hasher.hash_one(value);
        let tls_idx = usize::try_from(hash & TLS_CACHE_MASK).unwrap_or(0);
        if let Ok(Some(sym)) = TLS_CACHE.try_with(|cache| {
            let cell = cache.get(tls_idx)?;
            let (h, s, sym) = cell.get();
            (h == hash && s == value).then_some(sym)
        }) {
            return Some(sym);
        }
        let (interned, sym) = table.lookup_hashed(value, hash)?;
        let _ = TLS_CACHE.try_with(|cache| {
            if let Some(cell) = cache.get(tls_idx) {
                cell.set((hash, interned, sym));
            }
        });
        Some(sym)
    }

    /// Resolve this [`Symbol`] to its static string slice in lock-free `O(1)`.
    #[inline]
    #[must_use]
    pub fn as_str(self) -> &'static str {
        let idx = self.0 as usize;
        if let Some(&s) = PREINTERNED.get(idx) {
            return s;
        }
        global_interner().get_str(self).unwrap_or("")
    }
}

impl Deref for Symbol {
    type Target = str;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_str()
    }
}

impl AsRef<str> for Symbol {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Display for Symbol {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Debug for Symbol {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Debug::fmt(self.as_str(), f)
    }
}

impl PartialEq<str> for Symbol {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for Symbol {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for Symbol {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

impl PartialEq<Symbol> for str {
    #[inline]
    fn eq(&self, other: &Symbol) -> bool {
        self == other.as_str()
    }
}

impl PartialEq<Symbol> for &str {
    #[inline]
    fn eq(&self, other: &Symbol) -> bool {
        *self == other.as_str()
    }
}

impl PartialEq<Symbol> for String {
    #[inline]
    fn eq(&self, other: &Symbol) -> bool {
        self.as_str() == other.as_str()
    }
}

impl From<&str> for Symbol {
    #[inline]
    fn from(value: &str) -> Self {
        Self::intern(value)
    }
}

impl From<String> for Symbol {
    #[inline]
    fn from(value: String) -> Self {
        Self::intern(&value)
    }
}

impl From<&String> for Symbol {
    #[inline]
    fn from(value: &String) -> Self {
        Self::intern(value)
    }
}

/// Thread-safe scoped membership set. Symbols share the global ID namespace.
#[derive(Clone)]
pub struct Interner {
    inner: Arc<RwLock<IndexSet<Arc<str>, RandomState>>>,
}

impl Default for Interner {
    fn default() -> Self {
        Self::new()
    }
}

impl Debug for Interner {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let len = self.inner.read().len();
        f.debug_struct("Interner").field("len", &len).finish()
    }
}

impl Interner {
    /// Create a new interner pre-populated with `""` at [`Symbol::EMPTY`].
    #[must_use]
    pub fn new() -> Self {
        let mut set = IndexSet::with_capacity_and_hasher(2048, RandomState::new());
        set.insert(Arc::from(""));
        Self {
            inner: Arc::new(RwLock::new(set)),
        }
    }

    /// Register a globally unique symbol in this scope.
    #[must_use]
    pub fn intern(&self, value: &str) -> Symbol {
        let symbol = Symbol::intern(value);
        if !self.inner.read().contains(value) {
            self.inner.write().insert(Arc::from(value));
        }
        symbol
    }

    /// Look up a symbol registered in this scope.
    #[must_use]
    pub fn lookup(&self, value: &str) -> Option<Symbol> {
        self.inner.read().get(value).and_then(|s| Symbol::lookup(s))
    }

    /// Resolve a symbol registered in this scope.
    #[must_use]
    pub fn resolve(&self, symbol: Symbol) -> Arc<str> {
        self.inner
            .read()
            .get(symbol.as_str())
            .cloned()
            .unwrap_or_else(|| Arc::from(""))
    }

    /// Return the number of interned strings.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.read().len()
    }

    /// Return `true` if no strings beyond `""` have been interned.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() <= 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_intern_roundtrip() {
        let interner = Interner::new();
        assert_eq!(interner.intern(""), Symbol::EMPTY);
        let a = interner.intern("java/lang/Object");
        let b = interner.intern("java/lang/Object");
        let c = interner.intern("java/lang/String");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(&*interner.resolve(a), "java/lang/Object");
        assert_eq!(interner.lookup("java/lang/String"), Some(c));
        assert_eq!(interner.lookup("missing"), None);
    }

    #[test]
    fn test_global_symbol_intern_and_preinterned() {
        assert_eq!(Symbol::intern(""), Symbol::EMPTY);
        assert_eq!(Symbol::intern("java/lang/Object"), Symbol::OBJECT);
        assert_eq!(Symbol::intern("java/lang/String"), Symbol::STRING);
        assert_eq!(Symbol::intern("<init>"), Symbol::INIT);
        assert_eq!(Symbol::OBJECT.as_str(), "java/lang/Object");
        let x = Symbol::intern("com/example/InternTestType");
        let y = Symbol::intern("com/example/InternTestType");
        assert_eq!(x, y);
        assert_eq!(x.as_str(), "com/example/InternTestType");
        assert_eq!(Symbol::lookup("com/example/InternTestType"), Some(x));
        assert_eq!(Symbol::lookup("com/example/NeverInterned99999"), None);
    }

    #[test]
    fn radix_interner_expands_across_directories_and_errors_on_exhaustion() {
        // 2-bit L0 (4) x 2-bit L1 (4) x 2-bit chunk (4) = 64 total slots (slot 0 = "").
        let table: RadixInterner<2, 2, 2> = RadixInterner::new(8, &[""]);
        let mut syms = Vec::new();
        // Fill slots 1..64 — crosses both chunk (4) and L1 directory (16) boundaries!
        for i in 1..64 {
            let s = format!("sym_{i}");
            let sym = table.try_intern(&s).expect("should succeed up to capacity");
            assert_ne!(sym, Symbol::EMPTY);
            assert_eq!(sym.0, i);
            assert_eq!(table.get_str(sym), Some(s.as_str()));
            syms.push((sym, s));
        }
        // Re-interning existing symbols still succeeds even when full!
        for (sym, s) in &syms {
            assert_eq!(table.try_intern(s), Ok(*sym));
        }
        // Inserting a brand-new symbol beyond capacity MUST return Err (never Symbol::EMPTY!).
        assert_eq!(
            table.try_intern("overflow_symbol"),
            Err(InternerExhausted { capacity: 64 })
        );
        // Empty string still maps to Symbol::EMPTY.
        assert_eq!(table.try_intern(""), Ok(Symbol::EMPTY));
    }
}
