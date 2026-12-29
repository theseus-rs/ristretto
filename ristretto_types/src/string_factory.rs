use crate::Result;
use ristretto_classfile::{JAVA_8, JAVA_17, JavaStr, Version};
use ristretto_classloader::{Class, GcObject, Object, Reference, StringLayoutSpec, Value};
use ristretto_gc::{GarbageCollector, TYPE_ID_BYTE_ARRAY, TYPE_ID_CHAR_ARRAY};
use std::sync::{Arc, OnceLock};
use zerocopy::IntoBytes;

type Utf8Constructor = fn(Arc<Class>, &Arc<GarbageCollector>, &str) -> Result<Value>;
type Utf16Constructor = fn(Arc<Class>, &Arc<GarbageCollector>, Vec<u16>) -> Result<Value>;

/// Cached flat layout metadata for fast direct-offset `java.lang.String`
/// construction without layout scans or `TypeTable` lookups.
#[derive(Debug, Default)]
struct CachedStringSlots {
    layout: OnceLock<StringLayoutSpec>,
}

/// String constructors selected once for a VM's immutable runtime version.
///
/// Both VM and intrinsic conversions share these constructors. The synchronous
/// constructors use function pointers; asynchronous constructors use a cached
/// layout. Neither reads the VM version for each string. Content-dependent
/// Latin-1/UTF-16 selection remains per string.
#[derive(Clone, Debug)]
pub struct StringFactory {
    utf8: Utf8Constructor,
    utf16: Utf16Constructor,
    layout: Layout,
    slots: Arc<CachedStringSlots>,
}

#[derive(Clone, Copy, Debug)]
enum Layout {
    Legacy,
    Compact { hash_is_zero: bool },
}

impl StringFactory {
    /// Selects the constructors for the configured runtime during VM creation.
    #[must_use]
    pub fn new(version: &Version) -> Self {
        let slots = Arc::new(CachedStringSlots::default());
        if version <= &JAVA_8 {
            Self {
                utf8: legacy_utf8,
                utf16: legacy_utf16,
                layout: Layout::Legacy,
                slots,
            }
        } else if version >= &JAVA_17 {
            Self {
                utf8: compact_utf8::<true>,
                utf16: compact_utf16::<true>,
                layout: Layout::Compact { hash_is_zero: true },
                slots,
            }
        } else {
            Self {
                utf8: compact_utf8::<false>,
                utf16: compact_utf16::<false>,
                layout: Layout::Compact {
                    hash_is_zero: false,
                },
                slots,
            }
        }
    }

    /// Creates a string from Rust UTF-8 using the selected layout.
    ///
    /// # Errors
    /// Returns an error if the string class cannot be instantiated or its fields cannot be set.
    pub fn create_utf8(
        &self,
        class: Arc<Class>,
        collector: &Arc<GarbageCollector>,
        string: &str,
    ) -> Result<Value> {
        (self.utf8)(class, collector, string)
    }

    /// Creates a string from UTF-16 code units, preserving lone surrogates.
    ///
    /// # Errors
    /// Returns an error if the string class cannot be instantiated or its fields cannot be set.
    pub fn create_utf16(
        &self,
        class: Arc<Class>,
        collector: &Arc<GarbageCollector>,
        units: Vec<u16>,
    ) -> Result<Value> {
        (self.utf16)(class, collector, units)
    }

    /// Creates a string without inline full-cycle recovery or a staging payload.
    /// Encoding selection and payload initialization yield between 64 KiB batches.
    ///
    /// # Errors
    /// Returns an allocation, class-layout, or field-access error.
    pub async fn create_utf8_async(
        &self,
        class: Arc<Class>,
        collector: &Arc<GarbageCollector>,
        string: &str,
    ) -> Result<Value> {
        check_guards()?;
        // Fast path for normal-sized ASCII strings in Compact Strings layout (Java 9+):
        // try a single zero-temp-root TLAB allocation first, falling back to async slice copy.
        if matches!(self.layout, Layout::Compact { .. })
            && string.len() <= 64 * 1024
            && string.is_ascii()
        {
            let bytes: &[i8] = zerocopy::transmute_ref!(string.as_bytes());
            if string.len() <= Self::MAX_TLAB_MUTF8_BYTES
                && let Some(spec) = self.resolve_string_layout(&class, collector)
                && let Some(flat) = GcObject::try_new_string_tlab(collector, spec, None, bytes)
            {
                #[cfg(target_family = "wasm")]
                collector.step();
                return Ok(Value::Object(Some(flat)));
            }
            let array_obj =
                GcObject::try_from_primitive_slice_async(collector, TYPE_ID_BYTE_ARRAY, bytes)
                    .await?;
            return self
                .publish_async(class, collector, Some(0), array_obj)
                .await;
        }
        let encoding = utf8_encoding(string).await;
        let (coder, array_obj) = match self.layout {
            Layout::Legacy => {
                let units = string.encode_utf16();
                (
                    None,
                    payload(collector, TYPE_ID_CHAR_ARRAY, encoding.units, units).await?,
                )
            }
            Layout::Compact { .. } if encoding.characters == string.len() => (
                Some(0),
                payload(
                    collector,
                    TYPE_ID_BYTE_ARRAY,
                    string.len(),
                    string.bytes().map(u8::cast_signed),
                )
                .await?,
            ),
            Layout::Compact { .. } if encoding.latin1 => (
                Some(0),
                payload(
                    collector,
                    TYPE_ID_BYTE_ARRAY,
                    encoding.characters,
                    string.chars().map(|c| c as i8),
                )
                .await?,
            ),
            Layout::Compact { .. } => {
                let units = string.encode_utf16();
                let Some(length) = encoding.units.checked_mul(2) else {
                    return Err(ristretto_gc::Error::OutOfMemory.into());
                };
                let bytes = units.flat_map(|unit| unit.to_ne_bytes().map(u8::cast_signed));
                (
                    Some(1),
                    payload(collector, TYPE_ID_BYTE_ARRAY, length, bytes).await?,
                )
            }
        };
        self.publish_async(class, collector, coder, array_obj).await
    }

    /// Creates a string from UTF-16, retaining lone surrogates across suspension.
    /// Layout selection and initialization yield between 64 KiB input/output
    /// batches. Cancellation releases any partially constructed payload.
    ///
    /// # Errors
    /// Returns an allocation, class-layout, or field-access error.
    pub async fn create_utf16_async(
        &self,
        class: Arc<Class>,
        collector: &Arc<GarbageCollector>,
        units: Vec<u16>,
    ) -> Result<Value> {
        check_guards()?;
        let latin1 = matches!(self.layout, Layout::Compact { .. }) && utf16_is_latin1(&units).await;
        let (coder, array_obj) = match self.layout {
            Layout::Legacy => (
                None,
                payload(
                    collector,
                    TYPE_ID_CHAR_ARRAY,
                    units.len(),
                    units.into_iter(),
                )
                .await?,
            ),
            Layout::Compact { .. } if latin1 => {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "Latin-1 fits in a Java byte"
                )]
                let bytes = units.into_iter().map(|unit| unit as i8);
                (
                    Some(0),
                    payload(collector, TYPE_ID_BYTE_ARRAY, bytes.len(), bytes).await?,
                )
            }
            Layout::Compact { .. } => {
                let Some(length) = units.len().checked_mul(2) else {
                    return Err(ristretto_gc::Error::OutOfMemory.into());
                };
                let bytes = units
                    .into_iter()
                    .flat_map(|unit| unit.to_ne_bytes().map(u8::cast_signed));
                (
                    Some(1),
                    payload(collector, TYPE_ID_BYTE_ARRAY, length, bytes).await?,
                )
            }
        };
        self.publish_async(class, collector, coder, array_obj).await
    }

    /// Maximum MUTF-8 byte length eligible for the synchronous non-blocking TLAB string path.
    /// Kept well below Immix's 16 KiB `MAX_IMMIX_OBJECT_SIZE` even when expanded to UTF-16 (`2x`).
    const MAX_TLAB_MUTF8_BYTES: usize = 4096;

    /// Attempts to construct a `java.lang.String` from MUTF-8 bytes directly in the current
    /// thread's TLAB without blocking, yielding, or registering a temporary root for the backing
    /// array. Returns `None` if the layout cannot be resolved, the string exceeds the TLAB limit,
    /// MUTF-8 decoding fails, or the current TLAB lacks space.
    #[must_use]
    pub fn try_create_java_str_tlab(
        &self,
        class: &Arc<Class>,
        collector: &Arc<GarbageCollector>,
        java_str: &JavaStr,
    ) -> Option<Value> {
        let raw = java_str.as_bytes();
        if raw.len() > Self::MAX_TLAB_MUTF8_BYTES {
            return None;
        }
        let spec = self.resolve_string_layout(class, collector)?;
        match self.layout {
            Layout::Compact { .. } => {
                // Fast path (98%+ of JVM string literals): pure ASCII bytes are already valid
                // Latin-1 (`coder = 0`) and identical in MUTF-8, UTF-8, and Java's `byte[]`.
                if raw.is_ascii() {
                    let bytes: &[i8] = zerocopy::transmute_ref!(raw);
                    let flat = GcObject::try_new_string_tlab(collector, spec, None, bytes)?;
                    return Some(Value::Object(Some(flat)));
                }
                Self::try_create_compact_non_ascii_tlab(spec, collector, java_str)
            }
            Layout::Legacy => {
                let units = java_str.to_utf16().ok()?;
                let flat = GcObject::try_new_string_tlab(collector, spec, None, &units)?;
                Some(Value::Object(Some(flat)))
            }
        }
    }

    fn try_create_compact_non_ascii_tlab(
        spec: &StringLayoutSpec,
        collector: &Arc<GarbageCollector>,
        java_str: &JavaStr,
    ) -> Option<Value> {
        if let Some(s) = java_str.as_str() {
            if s.as_bytes().iter().all(|&byte| byte < 0xC4) {
                let mut stack_buf = [0i8; 256];
                let mut heap_buf = Vec::new();
                let slice: &[i8] = if s.len() <= stack_buf.len() {
                    let mut n = 0;
                    for c in s.chars() {
                        let slot = stack_buf.get_mut(n)?;
                        *slot = c as i8;
                        n += 1;
                    }
                    stack_buf.get(..n)?
                } else {
                    heap_buf.reserve(s.len());
                    for c in s.chars() {
                        heap_buf.push(c as i8);
                    }
                    &heap_buf
                };
                let flat = GcObject::try_new_string_tlab(collector, spec, None, slice)?;
                return Some(Value::Object(Some(flat)));
            }
            let _ = spec.coder_field()?;
            let mut stack_buf = [0u16; 256];
            let mut heap_buf = Vec::new();
            let units: &[u16] = if s.len() <= stack_buf.len() {
                let mut n = 0;
                for unit in s.encode_utf16() {
                    let slot = stack_buf.get_mut(n)?;
                    *slot = unit;
                    n += 1;
                }
                stack_buf.get(..n)?
            } else {
                heap_buf.extend(s.encode_utf16());
                &heap_buf
            };
            let bytes: &[i8] = zerocopy::transmute_ref!(units.as_bytes());
            let flat = GcObject::try_new_string_tlab(collector, spec, Some(1), bytes)?;
            return Some(Value::Object(Some(flat)));
        }

        // MUTF-8 containing NUL (`0xC0 0x80`), supplementary characters, or lone surrogates.
        let units = java_str.to_utf16().ok()?;
        if units.iter().all(|&unit| unit <= 0xFF) {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "all UTF-16 code units verified <= 0xFF"
            )]
            let bytes: Vec<i8> = units.iter().map(|&unit| unit as i8).collect();
            let flat = GcObject::try_new_string_tlab(collector, spec, None, &bytes)?;
            Some(Value::Object(Some(flat)))
        } else {
            let _ = spec.coder_field()?;
            let bytes: &[i8] = zerocopy::transmute_ref!(units.as_bytes());
            let flat = GcObject::try_new_string_tlab(collector, spec, Some(1), bytes)?;
            Some(Value::Object(Some(flat)))
        }
    }

    /// Returns the cached flat layout specification for `java.lang.String`, if already resolved.
    #[inline]
    #[must_use]
    pub fn cached_string_layout(&self) -> Option<StringLayoutSpec> {
        self.slots.layout.get().cloned()
    }

    /// Resolves and caches the flat layout specification for `java.lang.String`.
    #[inline]
    #[must_use]
    pub fn resolve_string_layout_spec(
        &self,
        class: &Arc<Class>,
        collector: &Arc<GarbageCollector>,
    ) -> Option<StringLayoutSpec> {
        self.resolve_string_layout(class, collector).cloned()
    }

    fn resolve_string_layout(
        &self,
        class: &Arc<Class>,
        collector: &Arc<GarbageCollector>,
    ) -> Option<&StringLayoutSpec> {
        if let Some(cached) = self.slots.layout.get() {
            return cached.matches(collector, class).then_some(cached);
        }
        let (compact, require_hash_is_zero) = match self.layout {
            Layout::Legacy => (false, false),
            Layout::Compact { hash_is_zero } => (true, hash_is_zero),
        };
        let spec = StringLayoutSpec::for_class(collector, class, compact, require_hash_is_zero)?;
        let _ = self.slots.layout.set(spec);
        self.slots
            .layout
            .get()
            .filter(|cached| cached.matches(collector, class))
    }

    async fn publish_async(
        &self,
        class: Arc<Class>,
        collector: &Arc<GarbageCollector>,
        coder: Option<i32>,
        array_obj: GcObject,
    ) -> Result<Value> {
        // Keep the payload rooted while field allocation or final publication waits.
        let array = Value::Object(Some(array_obj));
        if let Some(spec) = self.resolve_string_layout(&class, collector) {
            // `try_new_instance_with_layout_async` already zero-initializes `hash`, `hashIsZero`,
            // and `coder = 0` (Latin-1), so only `value` (and non-zero `coder = 1`) need writes.
            let flat =
                GcObject::try_new_instance_with_layout_async(collector, spec.instance_layout())
                    .await?;
            flat.set_field_at_offset(spec.value_field(), array)?;
            if let (Some(c), Some(coder_field)) = (coder, spec.coder_field())
                && c != 0
            {
                flat.set_field_at_offset(coder_field, Value::Int(c))?;
            }
            return Ok(Value::Object(Some(flat)));
        }
        let mut object = Object::new_in_async(collector, class).await?;
        if let Some(coder) = coder {
            object.set_value("coder", Value::Int(coder))?;
        }
        if matches!(self.layout, Layout::Compact { hash_is_zero: true }) {
            object.set_value("hashIsZero", Value::Int(0))?;
        }
        object.set_value("value", array)?;
        object.set_value("hash", Value::Int(0))?;
        Ok(Value::try_from_object_async(collector, object).await?)
    }
}

fn check_guards() -> Result<()> {
    if ristretto_gc::cell::has_guards() {
        return Err(ristretto_gc::Error::CollectionPhaseError(
            "asynchronous string construction requires released managed guards".into(),
        )
        .into());
    }
    Ok(())
}

struct Encoding {
    characters: usize,
    units: usize,
    latin1: bool,
}

// Valid UTF-8 contributes one UTF-16 unit for each leading byte, plus one for
// four-byte sequences. Counting bytes allows chunks to split a scalar without
// losing it or allocating an intermediate UTF-16 representation.
async fn utf8_encoding(string: &str) -> Encoding {
    let mut encoding = Encoding {
        characters: 0,
        units: 0,
        latin1: true,
    };
    let mut chunks = string.as_bytes().chunks(64 * 1024).peekable();
    while let Some(chunk) = chunks.next() {
        if chunk.is_ascii() {
            encoding.characters += chunk.len();
            encoding.units += chunk.len();
        } else {
            for &byte in chunk {
                let leading = usize::from(byte & 0xC0 != 0x80);
                encoding.characters += leading;
                encoding.units += leading + usize::from(byte >= 0xF0);
                encoding.latin1 &= byte < 0xC4;
            }
        }
        if chunks.peek().is_some() {
            yield_once().await;
        }
    }
    encoding
}

async fn utf16_is_latin1(units: &[u16]) -> bool {
    let mut chunks = units.chunks(32 * 1024).peekable();
    while let Some(chunk) = chunks.next() {
        if chunk.iter().any(|&unit| unit > 0xFF) {
            return false;
        }
        if chunks.peek().is_some() {
            yield_once().await;
        }
    }
    true
}

async fn yield_once() {
    let mut yielded = false;
    std::future::poll_fn(|cx| {
        if std::mem::replace(&mut yielded, true) {
            std::task::Poll::Ready(())
        } else {
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    })
    .await;
}

async fn payload<T: Copy + Send>(
    collector: &Arc<GarbageCollector>,
    type_id: u32,
    length: usize,
    mut values: impl Iterator<Item = T>,
) -> Result<GcObject> {
    Ok(
        GcObject::try_from_primitive_iter_async(collector, type_id, length, |_| {
            values
                .next()
                .ok_or_else(|| ristretto_gc::Error::OutOfMemory.into())
        })
        .await?,
    )
}

fn legacy_utf8(
    class: Arc<Class>,
    collector: &Arc<GarbageCollector>,
    string: &str,
) -> Result<Value> {
    legacy_utf16(class, collector, string.encode_utf16().collect())
}

fn legacy_utf16(
    class: Arc<Class>,
    collector: &Arc<GarbageCollector>,
    units: Vec<u16>,
) -> Result<Value> {
    let mut object = Object::new(class)?;
    let array = Value::try_new_object(collector, Reference::CharArray(units))?;
    object.set_value("value", array)?;
    object.set_value("hash", Value::Int(0))?;
    Ok(Value::try_from_object(collector, object)?)
}

fn compact_utf8<const HASH_IS_ZERO: bool>(
    class: Arc<Class>,
    collector: &Arc<GarbageCollector>,
    string: &str,
) -> Result<Value> {
    let (coder, bytes) = if string.is_ascii() {
        let bytes: &[i8] = zerocopy::transmute_ref!(string.as_bytes());
        (0, bytes.to_vec())
    } else if string.as_bytes().iter().all(|&byte| byte < 0xC4) {
        // Latin-1's non-ASCII characters have UTF-8 lead bytes C2/C3.
        (0, string.chars().map(|c| c as i8).collect())
    } else {
        // UTF-8's byte length covers non-ASCII UTF-16 text without repeatedly
        // growing the buffer. Mixed ASCII text may grow it.
        let mut bytes = Vec::with_capacity(string.len());
        for unit in string.encode_utf16() {
            bytes.extend_from_slice(&unit.to_ne_bytes().map(u8::cast_signed));
        }
        (1, bytes)
    };
    compact::<HASH_IS_ZERO>(class, collector, coder, bytes)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "shared constructor signature lets Java 8 reuse the UTF-16 allocation"
)]
fn compact_utf16<const HASH_IS_ZERO: bool>(
    class: Arc<Class>,
    collector: &Arc<GarbageCollector>,
    units: Vec<u16>,
) -> Result<Value> {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Latin-1 fits in a Java byte"
    )]
    let (coder, bytes) = if units.iter().all(|&unit| unit <= 0xFF) {
        (0, units.iter().map(|&unit| unit as i8).collect())
    } else {
        let bytes: &[i8] = zerocopy::transmute_ref!(units.as_bytes());
        (1, bytes.to_vec())
    };
    compact::<HASH_IS_ZERO>(class, collector, coder, bytes)
}

fn compact<const HASH_IS_ZERO: bool>(
    class: Arc<Class>,
    collector: &Arc<GarbageCollector>,
    coder: i32,
    bytes: Vec<i8>,
) -> Result<Value> {
    let mut object = Object::new(class)?;
    // This condition is a compile-time constant in each selected constructor.
    if HASH_IS_ZERO {
        object.set_value("hashIsZero", Value::Int(0))?;
    }
    object.set_value("coder", Value::Int(coder))?;
    let array = Value::try_new_object(collector, Reference::from(bytes))?;
    object.set_value("value", array)?;
    object.set_value("hash", Value::Int(0))?;
    Ok(Value::try_from_object(collector, object)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Error, JavaError, test_utils};
    use ristretto_classfile::{JAVA_9, JAVA_11, JAVA_16, JAVA_25};
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    fn string_class(version: Version) -> Result<Arc<Class>> {
        let fields: &[(&str, &str)] = if version <= JAVA_8 {
            &[("value", "[C"), ("hash", "I")]
        } else if version >= JAVA_17 {
            &[
                ("value", "[B"),
                ("hash", "I"),
                ("coder", "B"),
                ("hashIsZero", "Z"),
            ]
        } else {
            &[("value", "[B"), ("hash", "I"), ("coder", "B")]
        };
        let class = test_utils::class("java/lang/String", fields)?;
        class.finalize_field_layout()?;
        Ok(class)
    }

    fn collector(_compact: bool, limit: usize) -> Arc<GarbageCollector> {
        GarbageCollector::with_config(
            ristretto_gc::Configuration::builder()
                .diagnostics(true)
                .max_heap_bytes(limit)
                .allocation_threshold(usize::MAX)
                .incremental_step_size(1)
                .build(),
        )
    }

    fn assert_released(gc: &GarbageCollector) -> Result<()> {
        gc.collect_full()?;
        gc.collect_full()?;
        assert_eq!(gc.managed_bytes(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn encoding_counts_across_chunk_boundaries() {
        for offset in 0..4 {
            let mut input = "a".repeat(64 * 1024 - offset);
            input.push_str("\u{1f600}\u{e9}\u{100}\0");
            let encoding = utf8_encoding(&input).await;
            assert_eq!(encoding.characters, input.chars().count());
            assert_eq!(encoding.units, input.encode_utf16().count());
            assert!(!encoding.latin1);
        }
        let mut input = "\u{e9}".repeat(64 * 1024);
        input.push('\0');
        let encoding = utf8_encoding(&input).await;
        assert!(encoding.latin1);
        assert_eq!(encoding.characters, input.chars().count());
        assert_eq!(encoding.units, input.encode_utf16().count());
    }

    #[test]
    fn synchronous_string_constructors_preserve_layout_and_code_units() -> Result<()> {
        let gc = collector(false, 1024 * 1024);
        for version in [JAVA_8, JAVA_11, JAVA_17] {
            let factory = StringFactory::new(&version);
            let class = string_class(version)?;
            for input in ["", "ascii\0", "caf\u{e9}", "\u{100}", "a\u{1f600}b"] {
                let units = input.encode_utf16().collect::<Vec<_>>();
                for value in [
                    factory.create_utf8(class.clone(), &gc, input)?,
                    factory.create_utf16(class.clone(), &gc, units.clone())?,
                ] {
                    assert_eq!(value.as_string()?, input);
                    let string = value.as_object_ref()?;
                    assert_eq!(string.value("hash")?.as_i32()?, 0);
                    if version >= JAVA_17 {
                        assert_eq!(string.value("hashIsZero")?.as_i32()?, 0);
                    }
                    if version > JAVA_8 {
                        let wide = units.iter().any(|unit| *unit > 0xff);
                        assert_eq!(string.value("coder")?.as_i32()?, i32::from(wide));
                    }
                }
            }
            // A Java string can also contain unpaired UTF-16 surrogates.
            let units = vec![0xdc00, 0x61, 0xd800];
            let value = factory.create_utf16(class, &gc, units.clone())?;
            let backing = value.as_object_ref()?.value("value")?;
            if version == JAVA_8 {
                assert_eq!(&*backing.as_char_vec_ref()?, units.as_slice());
            } else {
                let bytes = units
                    .into_iter()
                    .flat_map(u16::to_ne_bytes)
                    .map(u8::cast_signed)
                    .collect::<Vec<_>>();
                assert_eq!(&*backing.as_byte_vec_ref()?, bytes.as_slice());
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn strings_recover_while_other_tasks_progress() -> Result<()> {
        for compact in [false, true] {
            for version in [JAVA_8, JAVA_9, JAVA_11, JAVA_16, JAVA_17, JAVA_25] {
                recover_strings(compact, version).await?;
            }
        }
        Ok(())
    }

    async fn recover_strings(compact: bool, version: Version) -> Result<()> {
        use std::cell::Cell;
        let gc = collector(compact, 512 * 1024);
        let factory = StringFactory::new(&version);
        let class = string_class(version)?;
        let input = "a\u{e9}\u{1f600}".repeat(16 * 1024);
        let done = Cell::new(false);
        let progress = Cell::new(0);
        let allocations = async {
            let result: Result<()> = async {
                for iteration in 0..10 {
                    let value = if iteration % 2 == 0 {
                        factory
                            .create_utf8_async(class.clone(), &gc, &input)
                            .await?
                    } else {
                        factory
                            .create_utf16_async(class.clone(), &gc, input.encode_utf16().collect())
                            .await?
                    };
                    assert_eq!(value.as_string()?, input);
                }
                Ok(())
            }
            .await;
            done.set(true);
            result
        };
        let companion = async {
            while !done.get() {
                progress.set(progress.get() + 1);
                tokio::task::yield_now().await;
            }
        };
        let (result, ()) = tokio::join!(allocations, companion);
        result?;
        assert!(progress.get() >= 10);
        let diagnostics = gc.diagnostics();
        assert!(diagnostics.async_allocation_recovery.count > 0);
        assert_eq!(diagnostics.allocation_recovery.count, 0);
        assert_eq!(diagnostics.full_collection_calls, 0);
        assert_released(&gc)?;
        Ok(())
    }

    #[tokio::test]
    async fn utf16_pressure_preserves_live_source() -> Result<()> {
        for compact in [false, true] {
            for version in [JAVA_8, JAVA_11, JAVA_17] {
                let gc = collector(compact, 256 * 1024);
                let source = Value::Object(Some(GcObject::try_from_primitive_slice(
                    &gc,
                    TYPE_ID_BYTE_ARRAY,
                    &vec![7i8; 100 * 1024],
                )?));
                let factory = StringFactory::new(&version);
                let result = factory
                    .create_utf16_async(string_class(version)?, &gc, vec![0xD800; 100 * 1024])
                    .await;
                assert!(matches!(
                    result,
                    Err(Error::JavaError(JavaError::OutOfMemoryError(_)))
                ));
                assert!(source.as_byte_vec_ref()?.iter().all(|&byte| byte == 7));
                assert!(gc.diagnostics().async_allocation_recovery.count > 0);
                assert_eq!(gc.diagnostics().allocation_recovery.count, 0);
                drop(source);
                assert_released(&gc)?;
            }
        }
        Ok(())
    }

    #[test]
    fn a_managed_guard_is_rejected_before_scanning_can_suspend() -> Result<()> {
        let gc = collector(false, 1024 * 1024);
        let factory = StringFactory::new(&JAVA_17);
        let class = string_class(JAVA_17)?;
        let source = ristretto_gc::Gc::try_new(&gc, ristretto_gc::cell::RwLock::new(7i8))?;
        let guard = source.read();
        let input = "a".repeat(128 * 1024);
        let mut cx = Context::from_waker(Waker::noop());
        let mut utf8 = std::pin::pin!(factory.create_utf8_async(class.clone(), &gc, &input));
        assert!(matches!(
            utf8.as_mut().poll(&mut cx),
            Poll::Ready(Err(Error::GcError(
                ristretto_gc::Error::CollectionPhaseError(_)
            )))
        ));
        let mut utf16 =
            std::pin::pin!(factory.create_utf16_async(class, &gc, vec![0u16; 128 * 1024]));
        assert!(matches!(
            utf16.as_mut().poll(&mut cx),
            Poll::Ready(Err(Error::GcError(
                ristretto_gc::Error::CollectionPhaseError(_)
            )))
        ));
        assert_eq!(*guard, 7);
        Ok(())
    }

    #[test]
    fn cancellation_releases_scanning_and_initialization_state() -> Result<()> {
        let input = "a".repeat(128 * 1024);
        for compact in [false, true] {
            for version in [JAVA_8, JAVA_11, JAVA_17] {
                for utf16 in [false, true] {
                    let gc = collector(compact, 1024 * 1024);
                    let factory = StringFactory::new(&version);
                    let class = string_class(version)?;
                    let mut completed = false;
                    // Cancel at every suspension up to and including publication.
                    for polls in 0..16 {
                        let mut future = Box::pin(async {
                            if utf16 {
                                factory
                                    .create_utf16_async(
                                        class.clone(),
                                        &gc,
                                        input.encode_utf16().collect(),
                                    )
                                    .await
                            } else {
                                factory.create_utf8_async(class.clone(), &gc, &input).await
                            }
                        });
                        let mut cx = Context::from_waker(Waker::noop());
                        for _ in 0..polls {
                            if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
                                assert_eq!(value?.as_string()?, input);
                                completed = true;
                                break;
                            }
                        }
                        drop(future);
                        assert_released(&gc)?;
                        if completed {
                            break;
                        }
                    }
                    assert!(completed, "fixture did not reach publication");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn tlab_java_str_preserves_all_encodings_and_layouts() -> Result<()> {
        let gc = collector(false, 4 * 1024 * 1024);
        let ctx = gc.register_context();
        ctx.with(|| -> Result<()> {
            // Prime the thread's TLAB with one normal allocation so bump space is available.
            let _prime = GcObject::try_from_primitive_slice(&gc, TYPE_ID_BYTE_ARRAY, &[0i8; 8])?;

            let long_latin1 = "\u{00e9}".repeat(300);
            let long_utf16 = "\u{2030}".repeat(300);
            let cases: Vec<&str> = vec![
                "",
                "Hello, world!",
                "caf\u{00e9}\u{00a0}\u{00b0}",
                "\u{2030}\u{221e}\u{2212}\u{20ac}",
                "a\0b",
                "a\u{1f600}b",
                &long_latin1,
                &long_utf16,
            ];

            for version in [JAVA_8, JAVA_11, JAVA_17, JAVA_25] {
                let factory = StringFactory::new(&version);
                let class = string_class(version)?;
                for input in &cases {
                    let js = ristretto_classfile::JavaString::from(*input);
                    let value = factory
                        .try_create_java_str_tlab(&class, &gc, &js)
                        .expect("TLAB allocation should succeed for <= 4096-byte strings");
                    assert_eq!(value.as_string()?, *input);
                    let obj = value.as_object_ref()?;
                    assert_eq!(obj.value("hash")?.as_i32()?, 0);
                    if version >= JAVA_17 {
                        assert_eq!(obj.value("hashIsZero")?.as_i32()?, 0);
                    }
                    if version > JAVA_8 {
                        let wide = input.encode_utf16().any(|u| u > 0xFF);
                        assert_eq!(obj.value("coder")?.as_i32()?, i32::from(wide));
                    }
                }

                // Lone surrogates in MUTF-8: [0xDC00, 'a', 0xD800]
                let lone_mutf8 = [0xED, 0xB0, 0x80, b'a', 0xED, 0xA0, 0x80];
                let lone_js = JavaStr::from_mutf8(&lone_mutf8)?;
                let lone_val = factory
                    .try_create_java_str_tlab(&class, &gc, lone_js)
                    .expect("TLAB allocation should preserve lone surrogates");
                let backing = lone_val.as_object_ref()?.value("value")?;
                let expected_units: [u16; 3] = [0xDC00, 0x0061, 0xD800];
                if version == JAVA_8 {
                    assert_eq!(&*backing.as_char_vec_ref()?, &expected_units);
                } else {
                    let expected_bytes: &[i8] = zerocopy::transmute_ref!(expected_units.as_bytes());
                    assert_eq!(&*backing.as_byte_vec_ref()?, expected_bytes);
                    assert_eq!(lone_val.as_object_ref()?.value("coder")?.as_i32()?, 1);
                }

                // Strings exceeding MAX_TLAB_MUTF8_BYTES return None for async fallback.
                let oversized = ristretto_classfile::JavaString::from("x".repeat(5000));
                assert!(
                    factory
                        .try_create_java_str_tlab(&class, &gc, &oversized)
                        .is_none()
                );

                // Exercise cached_string_layout and resolve_string_layout_spec.
                let fresh_factory = StringFactory::new(&version);
                assert!(fresh_factory.cached_string_layout().is_none());
                let resolved = fresh_factory
                    .resolve_string_layout_spec(&class, &gc)
                    .expect("string layout spec");
                assert!(fresh_factory.cached_string_layout().is_some());
                let _ = resolved;
            }
            Ok(())
        })?;
        Ok(())
    }

    #[tokio::test]
    async fn create_utf8_and_utf16_async_cover_all_encodings() -> Result<()> {
        let gc = collector(false, 8 * 1024 * 1024);
        let compact = StringFactory::new(&JAVA_17);
        let compact_cls = string_class(JAVA_17)?;
        let legacy = StringFactory::new(&JAVA_8);
        let legacy_cls = string_class(JAVA_8)?;

        // > 64 KiB ASCII bypasses fast path into Layout::Compact ASCII payload branch.
        let big_ascii = "a".repeat(65 * 1024);
        assert_eq!(
            compact
                .create_utf8_async(compact_cls.clone(), &gc, &big_ascii)
                .await?
                .as_string()?,
            big_ascii
        );
        // Short ASCII TLAB fast path + Latin-1 + UTF-16 in Compact, and UTF-8 in Legacy.
        assert_eq!(
            compact
                .create_utf8_async(compact_cls.clone(), &gc, "short")
                .await?
                .as_string()?,
            "short"
        );
        assert_eq!(
            compact
                .create_utf8_async(compact_cls.clone(), &gc, "caf\u{00e9}")
                .await?
                .as_string()?,
            "caf\u{00e9}"
        );
        assert_eq!(
            compact
                .create_utf8_async(compact_cls.clone(), &gc, "\u{20ac}10")
                .await?
                .as_string()?,
            "\u{20ac}10"
        );
        assert_eq!(
            legacy
                .create_utf8_async(legacy_cls.clone(), &gc, "leg\u{00e9}")
                .await?
                .as_string()?,
            "leg\u{00e9}"
        );
        // create_utf16_async across Legacy, Compact Latin-1, Compact UTF-16.
        assert_eq!(
            legacy
                .create_utf16_async(legacy_cls, &gc, vec![u16::from(b'A'), 0x00E9])
                .await?
                .as_string()?,
            "A\u{00e9}"
        );
        assert_eq!(
            compact
                .create_utf16_async(compact_cls.clone(), &gc, vec![u16::from(b'B'), 0x00E9])
                .await?
                .as_string()?,
            "B\u{00e9}"
        );
        assert_eq!(
            compact
                .create_utf16_async(compact_cls, &gc, vec![0x20AC, u16::from(b'1')])
                .await?
                .as_string()?,
            "\u{20ac}1"
        );
        Ok(())
    }
}
