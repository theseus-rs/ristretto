//! O(1) deduplicating JVM constant pool and `BootstrapMethods` builder.

use crate::error::Result;
use ahash::{AHashMap, RandomState};
use hashbrown::HashTable;
use ristretto_classfile::attributes::BootstrapMethod;
use ristretto_classfile::{Constant, ConstantPool, ReferenceKind};

#[inline]
fn decode_ascii_utf16<'a>(units: &[u16], buf: &'a mut [u8; 256]) -> Option<&'a str> {
    if units.len() > buf.len() {
        return None;
    }
    for (dst, &u) in buf.iter_mut().zip(units) {
        if u >= 0x80 {
            return None;
        }
        *dst = u8::try_from(u).ok()?;
    }
    let slice = buf.get(..units.len())?;
    std::str::from_utf8(slice).ok()
}

#[inline]
fn mutf8_hash(hasher: &RandomState, value: &str) -> u64 {
    if value.is_ascii() && !value.as_bytes().contains(&0) {
        hasher.hash_one(value.as_bytes())
    } else if let Ok(encoded) = ristretto_classfile::mutf8::to_bytes(value) {
        hasher.hash_one(encoded.as_slice())
    } else {
        hasher.hash_one(value.as_bytes())
    }
}

/// Candidate constant eligible for 2-byte `ldc` when placed in CP slots `#1..=#255`.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(super) enum LdcConst<'a> {
    Utf16(&'a [u16]),
    Str(&'a str),
    Int(i32),
    Float(u32),
}

/// Compact key unifying all non-UTF8 constant pool deduplication tables into a single map.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum CpKey {
    Class(u16),
    String(u16),
    Int(i32),
    Long(i64),
    Float(u32),
    Double(u64),
    NameAndType(u16, u16),
    FieldRef(u16, u16),
    MethodRef(u16, u16),
    IfaceMethodRef(u16, u16),
    MethodHandle(u8, u16),
    MethodType(u16),
    InvokeDynamic(u16, u16),
    Module(u16),
    Package(u16),
}

/// A serializable lambda call site to reconstruct from a `SerializedLambda`.
#[derive(Debug)]
pub(super) struct SerializableSite {
    pub indy: u16,
    pub implementation: u16,
    pub target: crate::sema::env::FunctionalTarget,
    pub captures: Vec<crate::types::Type>,
}

/// A deferred synthetic `$SwitchMap$` enum ordinal lookup table entry.
#[derive(Clone, Debug)]
pub(super) struct EnumSwitchMapEntry {
    /// A separate holder per enum keeps class initialization lazy.
    pub helper_class: String,
    /// Synthetic `static final int[]` field name on the holder class.
    pub field_name: String,
    /// Ordered distinct enum constant names (mapped to 1-based indices in the runtime `int[]`).
    pub constants: indexmap::IndexSet<String>,
}

/// Top-level shared `$SwitchMap$` table for all classes nested inside one top-level declaration.
#[derive(Debug)]
pub struct EnumSwitchMapTable {
    /// Synthetic holder class JVM internal name (e.g. `pkg/Outer$SwitchMap`).
    helper_class: String,
    next_suffix: usize,
    pub(super) entries: indexmap::IndexMap<String, EnumSwitchMapEntry>,
}

impl EnumSwitchMapTable {
    /// Create an empty table targeting `helper_class`.
    #[must_use]
    pub fn new(helper_class: String) -> Self {
        Self {
            helper_class,
            next_suffix: 0,
            entries: indexmap::IndexMap::new(),
        }
    }

    /// Share a holder across switches on the same enum, including nested classes.
    pub(super) fn map_for(
        &mut self,
        enum_internal: &str,
        table: &crate::sema::env::SymbolTable,
    ) -> &mut EnumSwitchMapEntry {
        self.entries
            .entry(enum_internal.to_owned())
            .or_insert_with(|| {
                let helper_class = loop {
                    let suffix = self.next_suffix;
                    self.next_suffix += 1;
                    if suffix == 0 {
                        break self.helper_class.clone();
                    }
                    let candidate = format!("{}${suffix}", self.helper_class);
                    if !table.class_exists(&candidate) {
                        break candidate;
                    }
                };
                EnumSwitchMapEntry {
                    helper_class,
                    field_name: format!("$SwitchMap${}", enum_internal.replace('/', "$")),
                    constants: indexmap::IndexSet::new(),
                }
            })
    }
}

/// Deduplicating wrapper around [`ConstantPool`] plus `BootstrapMethods` table.
#[derive(Debug, Default)]
pub struct ConstantPoolBuilder {
    pool: ConstantPool<'static>,
    /// Deduplication table indexing `CONSTANT_Utf8_info` slots directly in `self.pool` (zero duplicate `String` keys).
    utf8: HashTable<u16>,
    utf8_hasher: RandomState,
    entries: AHashMap<CpKey, u16>,
    /// Internal names of all non-array `CONSTANT_Class_info` entries (for JVMS §4.7.6 `InnerClasses`).
    nested_class_refs: Vec<String>,
    bootstrap_methods: Vec<BootstrapMethod>,
    bsm_index: AHashMap<(u16, Vec<u16>), u16>,
    pub(super) serializable_sites: Vec<SerializableSite>,
    /// Lexical methods for `EnclosingMethod` attributes inside deferred lambda bodies.
    pub(super) lambda_enclosing_methods: AHashMap<String, (String, String)>,
}

impl ConstantPoolBuilder {
    /// Create a new empty constant pool builder with pre-sized lookup maps.
    #[must_use]
    pub fn new() -> Self {
        Self {
            pool: ConstantPool::new(),
            utf8: HashTable::with_capacity(16),
            utf8_hasher: RandomState::new(),
            entries: AHashMap::with_capacity(16),
            nested_class_refs: Vec::new(),
            bootstrap_methods: Vec::new(),
            bsm_index: AHashMap::new(),
            serializable_sites: Vec::new(),
            lambda_enclosing_methods: AHashMap::new(),
        }
    }

    /// Borrow the underlying [`ConstantPool`].
    #[must_use]
    pub const fn pool(&self) -> &ConstantPool<'static> {
        &self.pool
    }

    /// Return all referenced nested-class internal names (`name.contains('$')`) interned in this pool.
    #[must_use]
    pub fn nested_class_refs(&self) -> &[String] {
        &self.nested_class_refs
    }

    /// Return collected `BootstrapMethods` entries (empty if no `invokedynamic` was emitted).
    #[must_use]
    pub fn bootstrap_methods(&self) -> &[BootstrapMethod] {
        &self.bootstrap_methods
    }

    /// Consume the builder and return `(ConstantPool, Vec<BootstrapMethod>)`.
    #[must_use]
    pub fn into_parts(self) -> (ConstantPool<'static>, Vec<BootstrapMethod>) {
        (self.pool, self.bootstrap_methods)
    }

    /// Intern a `CONSTANT_Utf8_info`.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool exceeds 65,534 entries.
    pub fn utf8(&mut self, value: &str) -> Result<u16> {
        let hash = mutf8_hash(&self.utf8_hasher, value);
        let pool = &self.pool;
        if let Some(&idx) = self.utf8.find(hash, |&slot| {
            pool.try_get_utf8(slot).is_ok_and(|s| s == value)
        }) {
            return Ok(idx);
        }
        let idx = self.pool.add_utf8(value)?;
        let pool = &self.pool;
        let hasher = &self.utf8_hasher;
        self.utf8.insert_unique(hash, idx, |&slot| {
            pool.try_get_utf8(slot)
                .map_or(0, |s| hasher.hash_one(s.as_bytes()))
        });
        Ok(idx)
    }

    #[inline]
    fn find_utf8(&self, value: &str) -> Option<u16> {
        let hash = mutf8_hash(&self.utf8_hasher, value);
        let pool = &self.pool;
        self.utf8
            .find(hash, |&slot| {
                pool.try_get_utf8(slot).is_ok_and(|s| s == value)
            })
            .copied()
    }

    /// Pre-intern `ldc`-eligible constants into low constant-pool slots (`#1..=#255`) so
    /// bytecode emits 2-byte `ldc` instead of 3-byte `ldc_w`.
    ///
    /// Places `CONSTANT_String` entries ahead of their backing `CONSTANT_Utf8` entries
    /// (JVMS §4.4 permits arbitrary constant pool reference order), allowing up to ~250 unique
    /// `ldc` constants to occupy 1-byte indices rather than ~125.
    pub(super) fn preintern_ldc_constants(
        &mut self,
        mut ranked: Vec<(LdcConst<'_>, u32)>,
        may_mix_str_and_utf16: bool,
    ) -> Result<()> {
        let budget = 255usize.saturating_sub(self.pool.len());
        if budget == 0 || ranked.is_empty() {
            return Ok(());
        }
        // The frequency map has randomized iteration order, even if every entry fits.
        ranked.sort_unstable_by_key(|&(item, count)| (std::cmp::Reverse(count), item));

        let mut deferred: Vec<LdcConst<'_>> = Vec::new();
        let mut seen_mixed: Option<ahash::AHashSet<String>> =
            may_mix_str_and_utf16.then(ahash::AHashSet::new);
        let mut stack_buf = [0u8; 256];
        for (item, _) in ranked {
            if self.pool.len() + deferred.len() >= 255 {
                break;
            }
            match item {
                LdcConst::Int(v) => {
                    let _ = self.integer(v)?;
                }
                LdcConst::Float(bits) => {
                    let _ = self.float(f32::from_bits(bits))?;
                }
                LdcConst::Str(s) => {
                    if let Some(existing_utf8) = self.find_utf8(s) {
                        let _ = self.intern_entry(
                            CpKey::String(existing_utf8),
                            Constant::String(existing_utf8),
                        )?;
                    } else if seen_mixed
                        .as_mut()
                        .is_none_or(|set| set.insert(s.to_owned()))
                    {
                        deferred.push(item);
                    }
                }
                LdcConst::Utf16(units) => {
                    if let Some(ascii) = decode_ascii_utf16(units, &mut stack_buf) {
                        if let Some(existing_utf8) = self.find_utf8(ascii) {
                            let _ = self.intern_entry(
                                CpKey::String(existing_utf8),
                                Constant::String(existing_utf8),
                            )?;
                        } else if seen_mixed
                            .as_mut()
                            .is_none_or(|set| set.insert(ascii.to_owned()))
                        {
                            deferred.push(item);
                        }
                    } else if let Ok(s) = String::from_utf16(units) {
                        if let Some(existing_utf8) = self.find_utf8(&s) {
                            let _ = self.intern_entry(
                                CpKey::String(existing_utf8),
                                Constant::String(existing_utf8),
                            )?;
                        } else if seen_mixed.as_mut().is_none_or(|set| set.insert(s)) {
                            deferred.push(item);
                        }
                    }
                }
            }
        }

        let base = self.pool.len();
        let count = deferred.len().min(255usize.saturating_sub(base));
        if count == 0 {
            return Ok(());
        }
        for i in 0..count {
            let future_utf8 = u16::try_from(base + count + 1 + i)
                .map_err(|_| crate::error::Error::Internal("constant pool overflow".into()))?;
            let str_slot = self.pool.add(Constant::String(future_utf8))?;
            debug_assert!(str_slot <= 255);
            self.entries.insert(CpKey::String(future_utf8), str_slot);
        }
        for (i, item) in deferred.into_iter().take(count).enumerate() {
            let actual_utf8 = match item {
                LdcConst::Str(s) => self.utf8(s)?,
                LdcConst::Utf16(units) => self.literal_utf8(units)?,
                LdcConst::Int(_) | LdcConst::Float(_) => continue,
            };
            debug_assert_eq!(
                usize::from(actual_utf8),
                base + count + 1 + i,
                "preinterned CONSTANT_String forward UTF-8 index mismatch"
            );
        }
        Ok(())
    }

    #[inline]
    fn intern_entry(&mut self, key: CpKey, constant: Constant<'static>) -> Result<u16> {
        if let Some(&idx) = self.entries.get(&key) {
            return Ok(idx);
        }
        let idx = self.pool.add(constant)?;
        self.entries.insert(key, idx);
        Ok(idx)
    }

    /// Intern a `CONSTANT_Class_info` (internal name, e.g. `"java/lang/Object"` or `"[I"`).
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn class(&mut self, internal_name: &str) -> Result<u16> {
        let name_idx = self.utf8(internal_name)?;
        let key = CpKey::Class(name_idx);
        if let Some(&idx) = self.entries.get(&key) {
            return Ok(idx);
        }
        if !internal_name.starts_with('[') && internal_name.contains('$') {
            self.nested_class_refs.push(internal_name.to_string());
        }
        let idx = self.pool.add(Constant::Class(name_idx))?;
        self.entries.insert(key, idx);
        Ok(idx)
    }

    /// Encode UTF-16 code units individually as required by modified UTF-8 (JVMS 4.4.7).
    pub(super) fn literal_utf8(&mut self, units: &[u16]) -> Result<u16> {
        let mut stack_buf = [0u8; 256];
        if let Some(ascii) = decode_ascii_utf16(units, &mut stack_buf) {
            return self.utf8(ascii);
        }
        if let Ok(text) = String::from_utf16(units) {
            return self.utf8(&text);
        }
        let mut bytes = Vec::with_capacity(units.len() * 3);
        for ch in char::decode_utf16(units.iter().copied()) {
            match ch {
                Ok(c) => bytes.extend(ristretto_classfile::mutf8::to_bytes(
                    c.encode_utf8(&mut [0; 4]),
                )?),
                Err(e) => {
                    let [hi, lo] = e.unpaired_surrogate().to_be_bytes();
                    bytes.extend([
                        0xed,
                        0x80 | ((hi & 0xf) << 2) | (lo >> 6),
                        0x80 | (lo & 0x3f),
                    ]);
                }
            }
        }
        let hash = self.utf8_hasher.hash_one(bytes.as_slice());
        let pool = &self.pool;
        if let Some(&idx) = self.utf8.find(hash, |&slot| {
            pool.try_get_utf8(slot)
                .is_ok_and(|s| s.as_bytes() == bytes.as_slice())
        }) {
            return Ok(idx);
        }
        let idx = self
            .pool
            .add(Constant::utf8(ristretto_classfile::JavaString::from_mutf8(
                bytes,
            )?))?;
        let pool = &self.pool;
        let hasher = &self.utf8_hasher;
        self.utf8.insert_unique(hash, idx, |&slot| {
            pool.try_get_utf8(slot)
                .map_or(0, |s| hasher.hash_one(s.as_bytes()))
        });
        Ok(idx)
    }

    pub(super) fn literal_string(&mut self, units: &[u16]) -> Result<u16> {
        let idx = self.literal_utf8(units)?;
        self.intern_entry(CpKey::String(idx), Constant::String(idx))
    }

    /// Intern a `CONSTANT_String_info`.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn string(&mut self, value: &str) -> Result<u16> {
        let utf8_idx = self.utf8(value)?;
        self.intern_entry(CpKey::String(utf8_idx), Constant::String(utf8_idx))
    }

    /// Intern a `CONSTANT_Integer_info`.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn integer(&mut self, value: i32) -> Result<u16> {
        self.intern_entry(CpKey::Int(value), Constant::Integer(value))
    }

    /// Intern a `CONSTANT_Long_info`.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn long(&mut self, value: i64) -> Result<u16> {
        self.intern_entry(CpKey::Long(value), Constant::Long(value))
    }

    /// Intern a `CONSTANT_Float_info`.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn float(&mut self, value: f32) -> Result<u16> {
        self.intern_entry(CpKey::Float(value.to_bits()), Constant::Float(value))
    }

    /// Intern a `CONSTANT_Double_info`.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn double(&mut self, value: f64) -> Result<u16> {
        self.intern_entry(CpKey::Double(value.to_bits()), Constant::Double(value))
    }

    /// Intern a `CONSTANT_NameAndType_info`.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn name_and_type(&mut self, name: &str, descriptor: &str) -> Result<u16> {
        let n = self.utf8(name)?;
        let d = self.utf8(descriptor)?;
        self.intern_entry(
            CpKey::NameAndType(n, d),
            Constant::NameAndType {
                name_index: n,
                descriptor_index: d,
            },
        )
    }

    /// Intern a `CONSTANT_Fieldref_info`.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn field_ref(&mut self, owner: &str, name: &str, descriptor: &str) -> Result<u16> {
        let c = self.class(owner)?;
        let nat = self.name_and_type(name, descriptor)?;
        self.intern_entry(
            CpKey::FieldRef(c, nat),
            Constant::FieldRef {
                class_index: c,
                name_and_type_index: nat,
            },
        )
    }

    /// Intern a `CONSTANT_Methodref_info`.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn method_ref(&mut self, owner: &str, name: &str, descriptor: &str) -> Result<u16> {
        let c = self.class(owner)?;
        let nat = self.name_and_type(name, descriptor)?;
        self.intern_entry(
            CpKey::MethodRef(c, nat),
            Constant::MethodRef {
                class_index: c,
                name_and_type_index: nat,
            },
        )
    }

    /// Intern a `CONSTANT_InterfaceMethodref_info`.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn interface_method_ref(
        &mut self,
        owner: &str,
        name: &str,
        descriptor: &str,
    ) -> Result<u16> {
        let c = self.class(owner)?;
        let nat = self.name_and_type(name, descriptor)?;
        self.intern_entry(
            CpKey::IfaceMethodRef(c, nat),
            Constant::InterfaceMethodRef {
                class_index: c,
                name_and_type_index: nat,
            },
        )
    }

    /// Intern a `CONSTANT_MethodHandle_info`.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn method_handle(&mut self, kind: ReferenceKind, reference_index: u16) -> Result<u16> {
        self.intern_entry(
            CpKey::MethodHandle(kind.kind(), reference_index),
            Constant::MethodHandle {
                reference_kind: kind,
                reference_index,
            },
        )
    }

    /// Intern a `CONSTANT_MethodType_info`.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn method_type(&mut self, descriptor: &str) -> Result<u16> {
        let d = self.utf8(descriptor)?;
        self.intern_entry(CpKey::MethodType(d), Constant::MethodType(d))
    }

    /// Intern a `BootstrapMethod` entry and return its 0-based bootstrap method index.
    ///
    /// # Errors
    ///
    /// Returns an error if the `BootstrapMethods` table exceeds the JVM 65,535-entry limit.
    pub fn add_bootstrap_method(&mut self, method_ref: u16, arguments: Vec<u16>) -> Result<u16> {
        let key = (method_ref, arguments);
        if let Some(&idx) = self.bsm_index.get(&key) {
            return Ok(idx);
        }
        if self.bootstrap_methods.len() >= usize::from(u16::MAX) {
            return Err(crate::error::Error::Internal(
                "BootstrapMethods count exceeds JVM 65535-entry limit".into(),
            ));
        }
        let idx = u16::try_from(self.bootstrap_methods.len()).map_err(|_| {
            crate::error::Error::Internal(
                "BootstrapMethods count exceeds JVM 65535-entry limit".into(),
            )
        })?;
        self.bootstrap_methods.push(BootstrapMethod {
            bootstrap_method_ref: key.0,
            arguments: key.1.clone(),
        });
        self.bsm_index.insert(key, idx);
        Ok(idx)
    }

    /// Intern a `CONSTANT_InvokeDynamic_info`.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn invoke_dynamic(
        &mut self,
        bootstrap_method_attr_index: u16,
        name: &str,
        descriptor: &str,
    ) -> Result<u16> {
        let nat = self.name_and_type(name, descriptor)?;
        self.intern_entry(
            CpKey::InvokeDynamic(bootstrap_method_attr_index, nat),
            Constant::InvokeDynamic {
                bootstrap_method_attr_index,
                name_and_type_index: nat,
            },
        )
    }

    /// Intern a `CONSTANT_Module_info` (Java 9+ `module-info.class`).
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn module(&mut self, name: &str) -> Result<u16> {
        let n = self.utf8(name)?;
        self.intern_entry(CpKey::Module(n), Constant::Module(n))
    }

    /// Intern a `CONSTANT_Package_info` (Java 9+ `module-info.class`).
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn package(&mut self, internal_name: &str) -> Result<u16> {
        let n = self.utf8(internal_name)?;
        self.intern_entry(CpKey::Package(n), Constant::Package(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preintern_ldc_constants_places_strings_in_1byte_slots_and_deduplicates() {
        let mut cp = ConstantPoolBuilder::new();
        let _ = cp.class("Example").expect("this_class");
        let _ = cp.class("java/lang/Object").expect("super_class");

        let names: Vec<String> = (0..200).map(|i| format!("str_{i}")).collect();
        let mut ranked: Vec<(LdcConst<'_>, u32)> = names
            .iter()
            .enumerate()
            .map(|(i, s)| {
                (
                    LdcConst::Str(s.as_str()),
                    u32::try_from(200 - i).unwrap_or(1),
                )
            })
            .collect();
        ranked.push((LdcConst::Int(100_000), 50));
        ranked.push((LdcConst::Float(3.5f32.to_bits()), 25));

        cp.preintern_ldc_constants(ranked, false)
            .expect("preintern");

        // All 200 strings + int + float must have 1-byte CP indices (<= 255) and deduplicate
        // without adding any duplicate entries.
        let len_after_preintern = cp.pool().len();
        for s in &names {
            let idx = cp.string(s).expect("string");
            assert!(idx <= 255, "expected 1-byte CP slot for {s}, got {idx}");
            let utf16: Vec<u16> = s.encode_utf16().collect();
            assert_eq!(cp.literal_string(&utf16).expect("literal_string"), idx);
        }
        assert!(cp.integer(100_000).expect("int") <= 255);
        assert!(cp.float(3.5).expect("float") <= 255);
        assert_eq!(cp.pool().len(), len_after_preintern);

        // Edge cases: empty list, existing UTF-8 reused via LdcConst::Str and LdcConst::Utf16
        let mut cp2 = ConstantPoolBuilder::new();
        cp2.preintern_ldc_constants(Vec::new(), false)
            .expect("empty preintern");
        let _ = cp2.utf8("already_utf8").expect("utf8");
        let _ = cp2.utf8("already_u16").expect("utf8_2");
        let u16_existing: Vec<u16> = "already_u16".encode_utf16().collect();
        let u16_new: Vec<u16> = "fresh_u16".encode_utf16().collect();
        let u16_surrogate: Vec<u16> = vec![0xD800];
        cp2.preintern_ldc_constants(
            vec![
                (LdcConst::Str("already_utf8"), 10),
                (LdcConst::Str("already_utf8"), 9),
                (LdcConst::Utf16(&u16_existing), 8),
                (LdcConst::Utf16(&u16_new), 7),
                (LdcConst::Utf16(&u16_surrogate), 6),
                (LdcConst::Int(999_999), 5),
                (LdcConst::Float(2.5f32.to_bits()), 4),
            ],
            false,
        )
        .expect("mixed preintern");
        assert!(cp2.string("already_utf8").expect("s1") <= 255);
        assert!(cp2.literal_string(&u16_existing).expect("s2") <= 255);
        assert!(cp2.literal_string(&u16_new).expect("s3") <= 255);
    }
}
