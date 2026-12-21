//! Ultra-fast, zero-copy JVM `.class` / `.sig` header, member, signature, annotation, and module reader.
//!
//! Skips `Code` attribute bytecode completely for maximum compiler throughput.

use crate::ast::{ModifierFlags, PrimitiveKind};
use crate::intern::Symbol;
use crate::sema::const_eval::ConstValue;
use crate::sema::env::{
    ClassKind, ClassSymbol, FieldSymbol, MethodSymbol, RecordCompSymbol, TypeParamSymbol,
};
use crate::span::{FileId, Span};
use crate::types::Type;
use ahash::AHashMap;
use std::borrow::Cow;
use std::collections::BTreeMap;

/// Compile-time constant value parsed from a field `ConstantValue` attribute or annotation element.
#[derive(Clone, Debug, PartialEq)]
pub enum BinaryConstValue {
    /// `int`, `boolean`, `byte`, `short`, or `char`.
    Int(i32),
    /// `long`.
    Long(i64),
    /// `float`.
    Float(f32),
    /// `double`.
    Double(f64),
    /// `java.lang.String`.
    String(Vec<u16>),
}

/// Binary annotation representation extracted from runtime-visible/invisible annotation attributes.
#[derive(Clone, Debug, PartialEq)]
pub struct BinaryAnnotation {
    /// Internal binary class name of the annotation (e.g., `"java/lang/FunctionalInterface"`).
    pub type_name: String,
    /// Element-value pairs (names -> simplified value string/const for compiler checks like `@Retention`, `@Target`, `@Deprecated`).
    pub values: BTreeMap<String, BinaryAnnotationValue>,
}

/// Simplified annotation element value read from a binary classfile.
#[derive(Clone, Debug, PartialEq)]
pub enum BinaryAnnotationValue {
    /// Primitive or String constant.
    Const(BinaryConstValue),
    /// Enum constant `(enum_internal_name, const_name)`.
    Enum(String, String),
    /// Class literal descriptor (e.g., `"Ljava/lang/String;"`).
    Class(String),
    /// Nested annotation.
    Annotation(BinaryAnnotation),
    /// Array of values.
    Array(Vec<Self>),
}

/// Binary field metadata.
#[derive(Clone, Debug)]
pub struct BinaryFieldInfo {
    /// Field name.
    pub name: String,
    /// Erased JVM field descriptor (e.g., `"Ljava/lang/String;"`).
    pub descriptor: String,
    /// Optional generic signature (`Signature` attribute).
    pub signature: Option<String>,
    /// JVM field access flags.
    pub access_flags: u16,
    /// Optional compile-time constant (`ConstantValue` attribute).
    pub constant_value: Option<BinaryConstValue>,
    /// Whether `@Deprecated` / `Deprecated` attribute is present.
    pub deprecated: bool,
    /// Annotations on this field.
    pub annotations: Vec<BinaryAnnotation>,
}

/// Binary method metadata.
#[derive(Clone, Debug)]
pub struct BinaryMethodInfo {
    /// Method name (`"<init>"`, `"<clinit>"`, or identifier).
    pub name: String,
    /// Erased JVM method descriptor (e.g., `"(ILjava/lang/String;)V"`).
    pub descriptor: String,
    /// Optional generic signature (`Signature` attribute).
    pub signature: Option<String>,
    /// JVM method access flags.
    pub access_flags: u16,
    /// Declared checked exceptions (`Exceptions` attribute, internal names).
    pub exceptions: Vec<String>,
    /// Parameter names from `MethodParameters`, if present.
    pub param_names: Vec<String>,
    /// Whether `AnnotationDefault` is present (optional `@interface` element).
    pub has_default_value: bool,
    /// Whether `Deprecated` attribute is present.
    pub deprecated: bool,
    /// Annotations on this method.
    pub annotations: Vec<BinaryAnnotation>,
}

/// Entry from a class's `InnerClasses` attribute.
#[derive(Clone, Debug)]
pub struct BinaryInnerClass {
    /// Internal name of the inner class (e.g. `"java/util/Map$Entry"`).
    pub inner_class: String,
    /// Internal name of the enclosing class, if a member class.
    pub outer_class: Option<String>,
    /// Simple source name, if not anonymous.
    pub simple_name: Option<String>,
    /// Declared source access flags of the inner class.
    pub access_flags: u16,
}

/// Entry from a record class's `Record` attribute.
#[derive(Clone, Debug)]
pub struct BinaryRecordComponent {
    /// Component name.
    pub name: String,
    /// Component descriptor.
    pub descriptor: String,
    /// Optional generic signature.
    pub signature: Option<String>,
}

/// Module export entry from a `module-info.class` `Module` attribute.
#[derive(Clone, Debug)]
pub struct BinaryModuleExport {
    /// Internal slash-separated package name (e.g., `"java/util"`).
    pub package: String,
    /// Target module names (empty for unqualified exports).
    pub to: Vec<String>,
}

/// Module requires entry from a `module-info.class` `Module` attribute.
#[derive(Clone, Debug)]
pub struct BinaryModuleRequire {
    /// Required module name.
    pub module: String,
    /// `requires` flags (`0x0020` = `TRANSITIVE`, `0x0040` = `STATIC_PHASE`).
    pub flags: u16,
}

/// Parsed `Module` attribute from `module-info.class`.
#[derive(Clone, Debug)]
pub struct BinaryModuleInfo {
    /// Module name (e.g., `"java.base"`).
    pub name: String,
    /// Module access flags (`0x0020` = `OPEN`).
    pub flags: u16,
    /// `ModuleResolution` attribute flag `DO_NOT_RESOLVE_BY_DEFAULT`.
    pub do_not_resolve_by_default: bool,
    /// Required modules.
    pub requires: Vec<BinaryModuleRequire>,
    /// Exported packages.
    pub exports: Vec<BinaryModuleExport>,
    /// Opened packages.
    pub opens: Vec<BinaryModuleExport>,
    /// Service interfaces used.
    pub uses: Vec<String>,
    /// Service implementations provided `(service, impls)`.
    pub provides: Vec<(String, Vec<String>)>,
}

/// Lightweight binary symbol metadata parsed from a `.class` or `ct.sym` `.sig` file.
#[derive(Clone, Debug)]
pub struct BinaryClassInfo {
    /// Internal JVM class name (e.g., `"java/lang/String"`).
    pub internal_name: String,
    /// Owning JPMS module name, if loaded from a module image/jmod/ct.sym.
    pub module_name: Option<String>,
    /// Direct superclass internal name (`None` for `java/lang/Object` and `module-info`).
    pub super_name: Option<String>,
    /// Direct superinterfaces (internal names).
    pub interfaces: Vec<String>,
    /// Class access flags.
    pub access_flags: u16,
    /// Major class file version.
    pub major_version: u16,
    /// Optional generic `Signature` attribute.
    pub signature: Option<String>,
    /// Declared fields.
    pub fields: Vec<BinaryFieldInfo>,
    /// Declared methods and constructors.
    pub methods: Vec<BinaryMethodInfo>,
    /// `InnerClasses` attribute entries.
    pub inner_classes: Vec<BinaryInnerClass>,
    /// `Record` attribute components, possibly empty even for a record.
    pub record_components: Vec<BinaryRecordComponent>,
    /// `PermittedSubclasses` attribute entries (Java 17+ sealed classes).
    pub permitted_subclasses: Vec<String>,
    /// `NestHost` internal name, if present.
    pub nest_host: Option<String>,
    /// `NestMembers` internal names.
    pub nest_members: Vec<String>,
    /// `Module` attribute (present for `module-info.class`).
    pub module: Option<BinaryModuleInfo>,
    /// Whether `Deprecated` attribute is present.
    pub deprecated: bool,
    /// Class-level annotations.
    pub annotations: Vec<BinaryAnnotation>,
}

impl BinaryClassInfo {
    /// Parse binary symbol metadata directly from `.class` or `.sig` bytes, skipping method `Code`.
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        clippy::excessive_nesting,
        reason = "JVMS §4 classfile metadata parser decodes fields, methods, and attributes in a single pass"
    )]
    pub fn parse(bytes: &[u8], module_name: Option<String>) -> Option<Self> {
        let mut r = Reader::new(bytes);
        let magic = r.u32()?;
        if magic != 0xCAFE_BABE {
            return None;
        }
        let major_version = read_class_version(&mut r)?;

        let cp_count = usize::from(r.u16()?);
        let cp = parse_constant_pool(&mut r, cp_count)?;

        let access_flags = r.u16()?;
        let this_idx = r.u16()?;
        let super_idx = r.u16()?;
        let internal_name = cp.class_name(this_idx).unwrap_or_default().into_owned();
        let super_name = if super_idx == 0 {
            None
        } else {
            cp.class_name(super_idx).map(Cow::into_owned)
        };

        let iface_count = usize::from(r.u16()?);
        let mut interfaces = Vec::with_capacity(iface_count);
        for _ in 0..iface_count {
            let idx = r.u16()?;
            if let Some(name) = cp.class_name(idx) {
                interfaces.push(name.into_owned());
            }
        }

        let field_count = usize::from(r.u16()?);
        let mut fields = Vec::with_capacity(field_count);
        for _ in 0..field_count {
            let f_flags = r.u16()?;
            let name_idx = r.u16()?;
            let desc_idx = r.u16()?;
            let attr_count = usize::from(r.u16()?);
            let mut signature = None;
            let mut constant_value = None;
            let mut deprecated = false;
            let mut annotations = Vec::new();
            for _ in 0..attr_count {
                let attr_name_idx = r.u16()?;
                let attr_len = r.u32()? as usize;
                let attr_bytes = r.slice(attr_len)?;
                let attr_name = cp.utf8(attr_name_idx).unwrap_or(Cow::Borrowed(""));
                match attr_name.as_ref() {
                    "Signature" => {
                        let mut ar = Reader::new(attr_bytes);
                        if let Some(idx) = ar.u16() {
                            signature = cp.utf8(idx).map(Cow::into_owned);
                        }
                    }
                    "ConstantValue" => {
                        let mut ar = Reader::new(attr_bytes);
                        if let Some(idx) = ar.u16() {
                            constant_value = cp.const_value(idx);
                        }
                    }
                    "Deprecated" => deprecated = true,
                    "RuntimeVisibleAnnotations" | "RuntimeInvisibleAnnotations" => {
                        parse_annotations_attr(attr_bytes, &cp, &mut annotations);
                    }
                    _ => {}
                }
            }
            fields.push(BinaryFieldInfo {
                name: cp.utf8(name_idx).unwrap_or_default().into_owned(),
                descriptor: cp.utf8(desc_idx).unwrap_or_default().into_owned(),
                signature,
                access_flags: f_flags,
                constant_value,
                deprecated,
                annotations,
            });
        }

        let method_count = usize::from(r.u16()?);
        let mut methods = Vec::with_capacity(method_count);
        for _ in 0..method_count {
            let m_flags = r.u16()?;
            let name_idx = r.u16()?;
            let desc_idx = r.u16()?;
            let attr_count = usize::from(r.u16()?);
            let mut signature = None;
            let mut exceptions = Vec::new();
            let mut param_names = Vec::new();
            let mut has_default_value = false;
            let mut deprecated = false;
            let mut annotations = Vec::new();
            for _ in 0..attr_count {
                let attr_name_idx = r.u16()?;
                let attr_len = r.u32()? as usize;
                let attr_bytes = r.slice(attr_len)?;
                let attr_name = cp.utf8(attr_name_idx).unwrap_or(Cow::Borrowed(""));
                match attr_name.as_ref() {
                    "Signature" => {
                        let mut ar = Reader::new(attr_bytes);
                        if let Some(idx) = ar.u16() {
                            signature = cp.utf8(idx).map(Cow::into_owned);
                        }
                    }
                    "Exceptions" => {
                        let mut ar = Reader::new(attr_bytes);
                        if let Some(cnt) = ar.u16() {
                            for _ in 0..cnt {
                                if let Some(idx) = ar.u16()
                                    && let Some(exc) = cp.class_name(idx)
                                {
                                    exceptions.push(exc.into_owned());
                                }
                            }
                        }
                    }
                    "MethodParameters" => {
                        let mut ar = Reader::new(attr_bytes);
                        if let Some(cnt) = ar.u8() {
                            for _ in 0..cnt {
                                if let Some(p_idx) = ar.u16() {
                                    let _p_flags = ar.u16();
                                    let pname = if p_idx == 0 {
                                        String::new()
                                    } else {
                                        cp.utf8(p_idx).unwrap_or_default().into_owned()
                                    };
                                    param_names.push(pname);
                                }
                            }
                        }
                    }
                    "AnnotationDefault" => has_default_value = true,
                    "Deprecated" => deprecated = true,
                    "RuntimeVisibleAnnotations" | "RuntimeInvisibleAnnotations" => {
                        parse_annotations_attr(attr_bytes, &cp, &mut annotations);
                    }
                    _ => {}
                }
            }
            methods.push(BinaryMethodInfo {
                name: cp.utf8(name_idx).unwrap_or_default().into_owned(),
                descriptor: cp.utf8(desc_idx).unwrap_or_default().into_owned(),
                signature,
                access_flags: m_flags,
                exceptions,
                param_names,
                has_default_value,
                deprecated,
                annotations,
            });
        }

        let class_attr_count = usize::from(r.u16()?);
        let mut signature = None;
        let mut inner_classes = Vec::new();
        let mut record_components = Vec::new();
        let mut permitted_subclasses = Vec::new();
        let mut nest_host = None;
        let mut nest_members = Vec::new();
        let mut module = None;
        let mut resolution = 0;
        let mut deprecated = false;
        let mut annotations = Vec::new();

        for _ in 0..class_attr_count {
            let attr_name_idx = r.u16()?;
            let attr_len = r.u32()? as usize;
            let attr_bytes = r.slice(attr_len)?;
            let attr_name = cp.utf8(attr_name_idx).unwrap_or(Cow::Borrowed(""));
            match attr_name.as_ref() {
                "Signature" => {
                    let mut ar = Reader::new(attr_bytes);
                    if let Some(idx) = ar.u16() {
                        signature = cp.utf8(idx).map(Cow::into_owned);
                    }
                }
                "InnerClasses" => {
                    let mut ar = Reader::new(attr_bytes);
                    if let Some(cnt) = ar.u16() {
                        for _ in 0..cnt {
                            let (Some(ic), Some(oc), Some(sn), Some(fl)) =
                                (ar.u16(), ar.u16(), ar.u16(), ar.u16())
                            else {
                                break;
                            };
                            if let Some(inner_name) = cp.class_name(ic) {
                                inner_classes.push(BinaryInnerClass {
                                    inner_class: inner_name.into_owned(),
                                    outer_class: if oc == 0 {
                                        None
                                    } else {
                                        cp.class_name(oc).map(Cow::into_owned)
                                    },
                                    simple_name: if sn == 0 {
                                        None
                                    } else {
                                        cp.utf8(sn).map(Cow::into_owned)
                                    },
                                    access_flags: fl,
                                });
                            }
                        }
                    }
                }
                "Record" => {
                    let mut ar = Reader::new(attr_bytes);
                    if let Some(cnt) = ar.u16() {
                        for _ in 0..cnt {
                            let (Some(n_idx), Some(d_idx), Some(a_cnt)) =
                                (ar.u16(), ar.u16(), ar.u16())
                            else {
                                break;
                            };
                            let mut comp_sig = None;
                            for _ in 0..a_cnt {
                                let (Some(an), Some(al)) = (ar.u16(), ar.u32()) else {
                                    break;
                                };
                                let Some(ab) = ar.slice(al as usize) else {
                                    break;
                                };
                                if cp.utf8(an).as_deref() == Some("Signature") {
                                    let mut sr = Reader::new(ab);
                                    if let Some(si) = sr.u16() {
                                        comp_sig = cp.utf8(si).map(Cow::into_owned);
                                    }
                                }
                            }
                            record_components.push(BinaryRecordComponent {
                                name: cp.utf8(n_idx).unwrap_or_default().into_owned(),
                                descriptor: cp.utf8(d_idx).unwrap_or_default().into_owned(),
                                signature: comp_sig,
                            });
                        }
                    }
                }
                "PermittedSubclasses" => {
                    let mut ar = Reader::new(attr_bytes);
                    if let Some(cnt) = ar.u16() {
                        for _ in 0..cnt {
                            if let Some(idx) = ar.u16()
                                && let Some(name) = cp.class_name(idx)
                            {
                                permitted_subclasses.push(name.into_owned());
                            }
                        }
                    }
                }
                "NestHost" => {
                    let mut ar = Reader::new(attr_bytes);
                    if let Some(idx) = ar.u16() {
                        nest_host = cp.class_name(idx).map(Cow::into_owned);
                    }
                }
                "NestMembers" => {
                    let mut ar = Reader::new(attr_bytes);
                    if let Some(cnt) = ar.u16() {
                        for _ in 0..cnt {
                            if let Some(idx) = ar.u16()
                                && let Some(name) = cp.class_name(idx)
                            {
                                nest_members.push(name.into_owned());
                            }
                        }
                    }
                }
                "ModuleResolution" => {
                    resolution = Reader::new(attr_bytes).u16()?;
                }
                "Module" => {
                    module = parse_module_attr(attr_bytes, &cp);
                }
                "Deprecated" => deprecated = true,
                "RuntimeVisibleAnnotations" | "RuntimeInvisibleAnnotations" => {
                    parse_annotations_attr(attr_bytes, &cp, &mut annotations);
                }
                _ => {}
            }
        }

        if let Some(info) = &mut module {
            info.do_not_resolve_by_default = resolution & 1 != 0;
        }
        Some(Self {
            internal_name,
            module_name,
            super_name,
            interfaces,
            access_flags,
            major_version,
            signature,
            fields,
            methods,
            inner_classes,
            record_components,
            permitted_subclasses,
            nest_host,
            nest_members,
            module,
            deprecated,
            annotations,
        })
    }

    /// Return `true` if this class is an interface (`ACC_INTERFACE`).
    #[must_use]
    pub const fn is_interface(&self) -> bool {
        (self.access_flags & 0x0200) != 0
    }

    /// Return `true` if this class is an annotation interface (`ACC_ANNOTATION`).
    #[must_use]
    pub const fn is_annotation(&self) -> bool {
        (self.access_flags & 0x2000) != 0
    }

    /// Return `true` if this class is an enum (`ACC_ENUM`).
    #[must_use]
    pub const fn is_enum(&self) -> bool {
        (self.access_flags & 0x4000) != 0
    }

    /// Return `true` if this class is `final` (`ACC_FINAL`).
    #[must_use]
    pub const fn is_final(&self) -> bool {
        (self.access_flags & 0x0010) != 0
    }

    /// Return `true` if this class is `abstract` (`ACC_ABSTRACT`).
    #[must_use]
    pub const fn is_abstract(&self) -> bool {
        (self.access_flags & 0x0400) != 0
    }

    /// Return `true` if this class is `public` (`ACC_PUBLIC`).
    #[must_use]
    pub const fn is_public(&self) -> bool {
        (self.access_flags & 0x0001) != 0
    }

    /// Recognize a Java record, including a record with zero components.
    ///
    /// The public component list does not distinguish an absent `Record` attribute
    /// from an empty one. In that case use the final subclass shape required by
    /// Java. The compiler's symbol reader checks the attribute directly.
    #[must_use]
    pub fn is_record(&self) -> bool {
        self.super_name.as_deref() == Some("java/lang/Record")
            && (!self.record_components.is_empty() || self.is_final())
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    const fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn u8(&mut self) -> Option<u8> {
        let v = *self.bytes.get(self.pos)?;
        self.pos += 1;
        Some(v)
    }

    fn u16(&mut self) -> Option<u16> {
        let s = self.bytes.get(self.pos..self.pos + 2)?;
        self.pos += 2;
        Some(u16::from_be_bytes([
            s.first().copied().unwrap_or(0),
            s.get(1).copied().unwrap_or(0),
        ]))
    }

    fn u32(&mut self) -> Option<u32> {
        let s = self.bytes.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        Some(u32::from_be_bytes([
            s.first().copied().unwrap_or(0),
            s.get(1).copied().unwrap_or(0),
            s.get(2).copied().unwrap_or(0),
            s.get(3).copied().unwrap_or(0),
        ]))
    }

    fn u64(&mut self) -> Option<u64> {
        let hi = u64::from(self.u32()?);
        let lo = u64::from(self.u32()?);
        Some((hi << 32) | lo)
    }

    fn slice(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        let s = self.bytes.get(self.pos..end)?;
        self.pos = end;
        Some(s)
    }
}

enum RawCpEntry<'a> {
    Empty,
    Utf8(&'a [u8]),
    Int(i32),
    Float(f32),
    Long(i64),
    Double(f64),
    Class(u16),
    String(u16),
    Module(u16),
    Package(u16),
    Other,
}

struct RawCp<'a> {
    entries: Vec<RawCpEntry<'a>>,
}

impl<'a> RawCp<'a> {
    fn utf8(&self, idx: u16) -> Option<Cow<'a, str>> {
        if let Some(RawCpEntry::Utf8(bytes)) = self.entries.get(usize::from(idx)) {
            if let Ok(s) = std::str::from_utf8(bytes) {
                Some(Cow::Borrowed(s))
            } else {
                ristretto_classfile::mutf8::from_bytes(bytes)
                    .ok()
                    .map(Cow::Owned)
            }
        } else {
            None
        }
    }

    fn class_name(&self, idx: u16) -> Option<Cow<'a, str>> {
        if let Some(RawCpEntry::Class(name_idx)) = self.entries.get(usize::from(idx)) {
            self.utf8(*name_idx)
        } else {
            None
        }
    }

    fn module_name(&self, idx: u16) -> Option<Cow<'a, str>> {
        if let Some(RawCpEntry::Module(name_idx)) = self.entries.get(usize::from(idx)) {
            self.utf8(*name_idx)
        } else {
            None
        }
    }

    fn package_name(&self, idx: u16) -> Option<Cow<'a, str>> {
        if let Some(RawCpEntry::Package(name_idx)) = self.entries.get(usize::from(idx)) {
            self.utf8(*name_idx)
        } else {
            None
        }
    }

    fn const_value(&self, idx: u16) -> Option<BinaryConstValue> {
        match self.entries.get(usize::from(idx))? {
            RawCpEntry::Int(v) => Some(BinaryConstValue::Int(*v)),
            RawCpEntry::Long(v) => Some(BinaryConstValue::Long(*v)),
            RawCpEntry::Float(v) => Some(BinaryConstValue::Float(*v)),
            RawCpEntry::Double(v) => Some(BinaryConstValue::Double(*v)),
            RawCpEntry::String(u) => {
                let RawCpEntry::Utf8(bytes) = self.entries.get(usize::from(*u))? else {
                    return None;
                };
                ristretto_classfile::mutf8::to_utf16(bytes)
                    .ok()
                    .map(BinaryConstValue::String)
            }
            RawCpEntry::Utf8(bytes) => ristretto_classfile::mutf8::to_utf16(bytes)
                .ok()
                .map(BinaryConstValue::String),
            _ => None,
        }
    }
}

fn parse_constant_pool<'a>(r: &mut Reader<'a>, cp_count: usize) -> Option<RawCp<'a>> {
    let mut entries = Vec::with_capacity(cp_count);
    entries.push(RawCpEntry::Empty);
    let mut i = 1usize;
    while i < cp_count {
        let tag = r.u8()?;
        match tag {
            1 => {
                let len = usize::from(r.u16()?);
                let data = r.slice(len)?;
                entries.push(RawCpEntry::Utf8(data));
                i += 1;
            }
            3 => {
                let bits = r.u32()?;
                entries.push(RawCpEntry::Int(i32::from_be_bytes(bits.to_be_bytes())));
                i += 1;
            }
            4 => {
                let bits = r.u32()?;
                entries.push(RawCpEntry::Float(f32::from_bits(bits)));
                i += 1;
            }
            5 => {
                let bits = r.u64()?;
                entries.push(RawCpEntry::Long(i64::from_be_bytes(bits.to_be_bytes())));
                entries.push(RawCpEntry::Empty);
                i += 2;
            }
            6 => {
                let bits = r.u64()?;
                entries.push(RawCpEntry::Double(f64::from_bits(bits)));
                entries.push(RawCpEntry::Empty);
                i += 2;
            }
            7 => {
                let name_idx = r.u16()?;
                entries.push(RawCpEntry::Class(name_idx));
                i += 1;
            }
            8 => {
                let str_idx = r.u16()?;
                entries.push(RawCpEntry::String(str_idx));
                i += 1;
            }
            9 | 10 | 11 | 12 | 17 | 18 => {
                let _ = r.slice(4)?;
                entries.push(RawCpEntry::Other);
                i += 1;
            }
            15 => {
                let _ = r.slice(3)?;
                entries.push(RawCpEntry::Other);
                i += 1;
            }
            16 => {
                let _ = r.slice(2)?;
                entries.push(RawCpEntry::Other);
                i += 1;
            }
            19 => {
                let name_idx = r.u16()?;
                entries.push(RawCpEntry::Module(name_idx));
                i += 1;
            }
            20 => {
                let name_idx = r.u16()?;
                entries.push(RawCpEntry::Package(name_idx));
                i += 1;
            }
            _ => return None,
        }
    }
    Some(RawCp { entries })
}

/// Maximum nesting depth for recursive JVMS annotation / `element_value` decoding.
const MAX_ANNOTATION_DEPTH: usize = 256;

fn parse_annotations_attr(bytes: &[u8], cp: &RawCp<'_>, out: &mut Vec<BinaryAnnotation>) {
    let mut r = Reader::new(bytes);
    let Some(count) = r.u16() else {
        return;
    };
    for _ in 0..count {
        if let Some(ann) = parse_annotation(&mut r, cp, 0) {
            out.push(ann);
        } else {
            break;
        }
    }
}

fn parse_annotation(r: &mut Reader<'_>, cp: &RawCp<'_>, depth: usize) -> Option<BinaryAnnotation> {
    if depth >= MAX_ANNOTATION_DEPTH {
        return None;
    }
    let type_idx = r.u16()?;
    let desc = cp.utf8(type_idx)?;
    let type_name = desc
        .strip_prefix('L')
        .and_then(|s| s.strip_suffix(';'))
        .unwrap_or(&desc)
        .to_string();
    let num_pairs = r.u16()?;
    let mut values = BTreeMap::new();
    for _ in 0..num_pairs {
        let name_idx = r.u16()?;
        let val = parse_element_value(r, cp, depth + 1)?;
        if let Some(name) = cp.utf8(name_idx) {
            values.insert(name.into_owned(), val);
        }
    }
    Some(BinaryAnnotation { type_name, values })
}

fn parse_element_value(
    r: &mut Reader<'_>,
    cp: &RawCp<'_>,
    depth: usize,
) -> Option<BinaryAnnotationValue> {
    if depth >= MAX_ANNOTATION_DEPTH {
        return None;
    }
    let tag = r.u8()?;
    match tag {
        b'B' | b'C' | b'D' | b'F' | b'I' | b'J' | b'S' | b'Z' | b's' => {
            let idx = r.u16()?;
            let cv = cp.const_value(idx)?;
            Some(BinaryAnnotationValue::Const(cv))
        }
        b'e' => {
            let type_idx = r.u16()?;
            let name_idx = r.u16()?;
            let desc = cp.utf8(type_idx)?;
            let internal = desc
                .strip_prefix('L')
                .and_then(|s| s.strip_suffix(';'))
                .unwrap_or(&desc)
                .to_string();
            let cname = cp.utf8(name_idx)?.into_owned();
            Some(BinaryAnnotationValue::Enum(internal, cname))
        }
        b'c' => {
            let idx = r.u16()?;
            let desc = cp.utf8(idx)?.into_owned();
            Some(BinaryAnnotationValue::Class(desc))
        }
        b'@' => Some(BinaryAnnotationValue::Annotation(parse_annotation(
            r,
            cp,
            depth + 1,
        )?)),
        b'[' => {
            let count = r.u16()?;
            let mut arr = Vec::with_capacity(usize::from(count).min(r.remaining()));
            for _ in 0..count {
                arr.push(parse_element_value(r, cp, depth + 1)?);
            }
            Some(BinaryAnnotationValue::Array(arr))
        }
        _ => None,
    }
}

fn parse_module_attr(bytes: &[u8], cp: &RawCp<'_>) -> Option<BinaryModuleInfo> {
    let mut r = Reader::new(bytes);
    let mod_idx = r.u16()?;
    let flags = r.u16()?;
    let _version_idx = r.u16()?;
    let name = cp.module_name(mod_idx)?.into_owned();

    let req_count = r.u16()?;
    let mut requires = Vec::with_capacity(usize::from(req_count));
    for _ in 0..req_count {
        let m_idx = r.u16()?;
        let r_flags = r.u16()?;
        let _r_ver = r.u16()?;
        if let Some(m_name) = cp.module_name(m_idx) {
            requires.push(BinaryModuleRequire {
                module: m_name.into_owned(),
                flags: r_flags,
            });
        }
    }

    let exp_count = r.u16()?;
    let mut exports = Vec::with_capacity(usize::from(exp_count));
    for _ in 0..exp_count {
        let p_idx = r.u16()?;
        let _e_flags = r.u16()?;
        let to_count = r.u16()?;
        let mut to = Vec::with_capacity(usize::from(to_count));
        for _ in 0..to_count {
            let t_idx = r.u16()?;
            if let Some(t_name) = cp.module_name(t_idx) {
                to.push(t_name.into_owned());
            }
        }
        if let Some(pkg) = cp.package_name(p_idx) {
            exports.push(BinaryModuleExport {
                package: pkg.into_owned(),
                to,
            });
        }
    }

    let opens_count = r.u16()?;
    let mut opens = Vec::with_capacity(usize::from(opens_count));
    for _ in 0..opens_count {
        let p_idx = r.u16()?;
        let _o_flags = r.u16()?;
        let to_count = r.u16()?;
        let mut to = Vec::with_capacity(usize::from(to_count));
        for _ in 0..to_count {
            let t_idx = r.u16()?;
            if let Some(t_name) = cp.module_name(t_idx) {
                to.push(t_name.into_owned());
            }
        }
        if let Some(pkg) = cp.package_name(p_idx) {
            opens.push(BinaryModuleExport {
                package: pkg.into_owned(),
                to,
            });
        }
    }

    let uses_count = r.u16()?;
    let mut uses = Vec::with_capacity(usize::from(uses_count));
    for _ in 0..uses_count {
        let s_idx = r.u16()?;
        if let Some(s_name) = cp.class_name(s_idx) {
            uses.push(s_name.into_owned());
        }
    }

    let prov_count = r.u16()?;
    let mut provides = Vec::with_capacity(usize::from(prov_count));
    for _ in 0..prov_count {
        let s_idx = r.u16()?;
        let w_count = r.u16()?;
        let mut withs = Vec::with_capacity(usize::from(w_count));
        for _ in 0..w_count {
            let w_idx = r.u16()?;
            if let Some(w_name) = cp.class_name(w_idx) {
                withs.push(w_name.into_owned());
            }
        }
        if let Some(s_name) = cp.class_name(s_idx) {
            provides.push((s_name.into_owned(), withs));
        }
    }

    Some(BinaryModuleInfo {
        do_not_resolve_by_default: false,
        name,
        flags,
        requires,
        exports,
        opens,
        uses,
        provides,
    })
}

/// Skip a single JVMS `element_value` without allocating.
fn skip_element_value(r: &mut Reader<'_>, depth: usize) -> Option<()> {
    if depth >= MAX_ANNOTATION_DEPTH {
        return None;
    }
    let tag = r.u8()?;
    match tag {
        b'B' | b'C' | b'D' | b'F' | b'I' | b'J' | b'S' | b'Z' | b's' | b'c' => {
            let _ = r.u16()?;
        }
        b'e' => {
            let _ = r.u32()?;
        }
        b'@' => {
            let _ = r.u16()?;
            let num_pairs = r.u16()?;
            skip_annotation_pairs(r, num_pairs, depth + 1)?;
        }
        b'[' => {
            let count = r.u16()?;
            for _ in 0..count {
                skip_element_value(r, depth + 1)?;
            }
        }
        _ => return None,
    }
    Some(())
}

/// Skip `num_pairs` annotation element-value pairs without allocating.
fn skip_annotation_pairs(r: &mut Reader<'_>, num_pairs: u16, depth: usize) -> Option<()> {
    if depth >= MAX_ANNOTATION_DEPTH {
        return None;
    }
    for _ in 0..num_pairs {
        let _ = r.u16()?;
        skip_element_value(r, depth + 1)?;
    }
    Some(())
}

/// Skip `attr_count` attributes in a classfile stream without inspecting their payloads.
fn skip_attributes(r: &mut Reader<'_>, attr_count: usize) -> Option<()> {
    for _ in 0..attr_count {
        let _ = r.u16()?;
        let len = r.u32()? as usize;
        let _ = r.slice(len)?;
    }
    Some(())
}

fn scan_field_annotations(
    bytes: &[u8],
    cp: &RawCp<'_>,
    deprecated: &mut bool,
    has_native: &mut bool,
) {
    let mut r = Reader::new(bytes);
    let Some(count) = r.u16() else {
        return;
    };
    for _ in 0..count {
        let (Some(type_idx), Some(num_pairs)) = (r.u16(), r.u16()) else {
            return;
        };
        if let Some(desc) = cp.utf8(type_idx) {
            let type_name = desc
                .strip_prefix('L')
                .and_then(|s| s.strip_suffix(';'))
                .unwrap_or(&desc);
            match type_name {
                "java/lang/Deprecated" => *deprecated = true,
                "java/lang/annotation/Native" => *has_native = true,
                _ => {}
            }
        }
        if skip_annotation_pairs(&mut r, num_pairs, 0).is_none() {
            return;
        }
    }
}

/// Returns `true` if the method satisfies JVMS §2.9.3 signature-polymorphic
/// criteria: declared in `java/lang/invoke/MethodHandle` or
/// `java/lang/invoke/VarHandle`, with `ACC_VARARGS | ACC_NATIVE` and a single
/// `Object[]` formal parameter.
///
/// Checked alongside `@MethodHandle.PolymorphicSignature` because `lib/ct.sym`
/// `.sig` files (used by `--release`) strip non-public annotations such as
/// package-private `MethodHandle$PolymorphicSignature`.
#[must_use]
pub(crate) fn is_jvms_polymorphic_signature(
    owner: &str,
    access_flags: u16,
    descriptor: &str,
) -> bool {
    const ACC_VARARGS_NATIVE: u16 = 0x0080 | 0x0100;
    matches!(
        owner,
        "java/lang/invoke/MethodHandle" | "java/lang/invoke/VarHandle"
    ) && (access_flags & ACC_VARARGS_NATIVE) == ACC_VARARGS_NATIVE
        && descriptor.starts_with("([Ljava/lang/Object;)")
}

fn scan_method_annotations(
    bytes: &[u8],
    cp: &RawCp<'_>,
    deprecated: &mut bool,
    safe_varargs: &mut bool,
    is_polymorphic_signature: &mut bool,
) {
    let mut r = Reader::new(bytes);
    let Some(count) = r.u16() else {
        return;
    };
    for _ in 0..count {
        let (Some(type_idx), Some(num_pairs)) = (r.u16(), r.u16()) else {
            return;
        };
        if let Some(desc) = cp.utf8(type_idx) {
            let type_name = desc
                .strip_prefix('L')
                .and_then(|s| s.strip_suffix(';'))
                .unwrap_or(&desc);
            match type_name {
                "java/lang/Deprecated" => *deprecated = true,
                "java/lang/SafeVarargs" => *safe_varargs = true,
                "java/lang/invoke/MethodHandle$PolymorphicSignature" => {
                    *is_polymorphic_signature = true;
                }
                _ => {}
            }
        }
        if skip_annotation_pairs(&mut r, num_pairs, 0).is_none() {
            return;
        }
    }
}

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Tracks 4 independent JDK meta-annotation flags decoded directly from class attributes"
)]
struct ClassAnnotationFlags {
    deprecated: bool,
    has_functional_interface: bool,
    documented: bool,
    inherited: bool,
    repeatable_container: Option<String>,
    annotation_targets: Option<Vec<String>>,
    retention: Option<String>,
}

#[expect(
    clippy::too_many_lines,
    reason = "Single-pass JVMS RuntimeVisible/InvisibleAnnotations decoder for class symbols"
)]
fn scan_class_annotations(bytes: &[u8], cp: &RawCp<'_>, out: &mut ClassAnnotationFlags) {
    let mut r = Reader::new(bytes);
    let Some(count) = r.u16() else {
        return;
    };
    for _ in 0..count {
        let (Some(type_idx), Some(num_pairs)) = (r.u16(), r.u16()) else {
            return;
        };
        let Some(desc) = cp.utf8(type_idx) else {
            if skip_annotation_pairs(&mut r, num_pairs, 0).is_none() {
                return;
            }
            continue;
        };
        let type_name = desc
            .strip_prefix('L')
            .and_then(|s| s.strip_suffix(';'))
            .unwrap_or(&desc);
        match type_name {
            "java/lang/Deprecated" => {
                out.deprecated = true;
                if skip_annotation_pairs(&mut r, num_pairs, 0).is_none() {
                    return;
                }
            }
            "java/lang/FunctionalInterface" => {
                out.has_functional_interface = true;
                if skip_annotation_pairs(&mut r, num_pairs, 0).is_none() {
                    return;
                }
            }
            "java/lang/annotation/Documented" => {
                out.documented = true;
                if skip_annotation_pairs(&mut r, num_pairs, 0).is_none() {
                    return;
                }
            }
            "java/lang/annotation/Inherited" => {
                out.inherited = true;
                if skip_annotation_pairs(&mut r, num_pairs, 0).is_none() {
                    return;
                }
            }
            "java/lang/annotation/Repeatable" => {
                for _ in 0..num_pairs {
                    let Some(name_idx) = r.u16() else {
                        return;
                    };
                    if out.repeatable_container.is_none()
                        && cp.utf8(name_idx).as_deref() == Some("value")
                    {
                        let Some(val) = parse_element_value(&mut r, cp, 0) else {
                            return;
                        };
                        if let BinaryAnnotationValue::Class(c_desc) = val {
                            out.repeatable_container =
                                Some(Type::from_descriptor(&c_desc).internal_name());
                        }
                    } else if skip_element_value(&mut r, 0).is_none() {
                        return;
                    }
                }
            }
            "java/lang/annotation/Target" => {
                for _ in 0..num_pairs {
                    let Some(name_idx) = r.u16() else {
                        return;
                    };
                    if out.annotation_targets.is_none()
                        && cp.utf8(name_idx).as_deref() == Some("value")
                    {
                        let Some(val) = parse_element_value(&mut r, cp, 0) else {
                            return;
                        };
                        if let BinaryAnnotationValue::Array(values) = val {
                            out.annotation_targets = Some(
                                values
                                    .into_iter()
                                    .filter_map(|v| match v {
                                        BinaryAnnotationValue::Enum(_, name) => Some(name),
                                        _ => None,
                                    })
                                    .collect(),
                            );
                        }
                    } else if skip_element_value(&mut r, 0).is_none() {
                        return;
                    }
                }
            }
            "java/lang/annotation/Retention" => {
                for _ in 0..num_pairs {
                    let Some(name_idx) = r.u16() else {
                        return;
                    };
                    if out.retention.is_none() && cp.utf8(name_idx).as_deref() == Some("value") {
                        let Some(val) = parse_element_value(&mut r, cp, 0) else {
                            return;
                        };
                        if let BinaryAnnotationValue::Enum(_, enum_val) = val {
                            out.retention = Some(enum_val);
                        }
                    } else if skip_element_value(&mut r, 0).is_none() {
                        return;
                    }
                }
            }
            _ => {
                if skip_annotation_pairs(&mut r, num_pairs, 0).is_none() {
                    return;
                }
            }
        }
    }
}

/// Resolve pre-Java 11 `NestHost` by walking `InnerClasses` attribute bytes when `NestHost`
/// is absent and `this_name` is a nested class.
fn resolve_inner_nest_host(inner_classes_bytes: &[u8], cp: &RawCp<'_>, start_name: &str) -> Symbol {
    let mut r = Reader::new(inner_classes_bytes);
    let Some(cnt) = r.u16() else {
        return Symbol::intern(start_name);
    };
    let mut pairs: smallvec::SmallVec<[(u16, u16); 16]> =
        smallvec::SmallVec::with_capacity(usize::from(cnt));
    for _ in 0..cnt {
        let (Some(ic), Some(oc), Some(_sn), Some(_fl)) = (r.u16(), r.u16(), r.u16(), r.u16())
        else {
            break;
        };
        if oc != 0 {
            pairs.push((ic, oc));
        }
    }
    let mut host = Cow::Borrowed(start_name);
    for _ in 0..pairs.len() {
        let mut next_outer: Option<Cow<'_, str>> = None;
        for &(ic, oc) in &pairs {
            if cp.class_name(ic).as_deref() == Some(host.as_ref()) {
                next_outer = cp.class_name(oc);
                break;
            }
        }
        if let Some(outer) = next_outer {
            host = outer;
        } else {
            break;
        }
    }
    Symbol::intern(&host)
}

/// Parse a `.class` or `ct.sym` `.sig` file directly into a [`ClassSymbol`] without allocating an
/// intermediate [`BinaryClassInfo`], intermediate generic signature ASTs, or unused annotations.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "Direct single-pass JVMS classfile -> ClassSymbol parser eliminates intermediate allocations"
)]
pub(crate) fn parse_class_symbol(bytes: &[u8], module_name: Option<String>) -> Option<ClassSymbol> {
    let mut r = Reader::new(bytes);
    let magic = r.u32()?;
    if magic != 0xCAFE_BABE {
        return None;
    }
    read_class_version(&mut r)?;

    let cp_count = usize::from(r.u16()?);
    let cp = parse_constant_pool(&mut r, cp_count)?;

    let access_flags = r.u16()?;
    let this_idx = r.u16()?;
    let super_idx = r.u16()?;
    let this_name = cp.class_name(this_idx).unwrap_or_default();
    let internal_sym = Symbol::intern(&this_name);
    let package = Symbol::intern(this_name.rsplit_once('/').map_or("", |(p, _)| p));
    let super_name = if super_idx == 0 {
        None
    } else {
        cp.class_name(super_idx)
    };

    let iface_count = usize::from(r.u16()?);
    let mut iface_indices: smallvec::SmallVec<[u16; 4]> =
        smallvec::SmallVec::with_capacity(iface_count);
    for _ in 0..iface_count {
        iface_indices.push(r.u16()?);
    }

    // Record field/method section offsets and skip over them so class-level attributes
    // (`Signature`, `InnerClasses`, `Record`, `NestHost`) are decoded before fields & methods.
    let field_count = usize::from(r.u16()?);
    let fields_pos = r.pos;
    for _ in 0..field_count {
        let _flags = r.u16()?;
        let _name = r.u16()?;
        let _desc = r.u16()?;
        let attr_count = usize::from(r.u16()?);
        skip_attributes(&mut r, attr_count)?;
    }

    let method_count = usize::from(r.u16()?);
    let methods_pos = r.pos;
    for _ in 0..method_count {
        let _flags = r.u16()?;
        let _name = r.u16()?;
        let _desc = r.u16()?;
        let attr_count = usize::from(r.u16()?);
        skip_attributes(&mut r, attr_count)?;
    }

    // Decode class-level attributes first.
    let class_attr_count = usize::from(r.u16()?);
    let mut class_sig_idx: Option<u16> = None;
    let mut inner_classes_bytes: Option<&[u8]> = None;
    let mut record_attr_bytes: Option<&[u8]> = None;
    let mut permitted_subclasses = Vec::new();
    let mut nest_host_attr: Option<Symbol> = None;
    let mut ann_flags = ClassAnnotationFlags::default();

    let mut found_self_inner = false;
    let mut self_simple_name: Option<Symbol> = None;
    let mut enclosing_class: Option<Symbol> = None;
    let mut declared_inner_flags = access_flags;
    let mut nested_classes = AHashMap::new();

    for _ in 0..class_attr_count {
        let attr_name_idx = r.u16()?;
        let attr_len = r.u32()? as usize;
        let attr_bytes = r.slice(attr_len)?;
        let Some(attr_name) = cp.utf8(attr_name_idx) else {
            continue;
        };
        match attr_name.as_ref() {
            "Signature" => {
                let mut ar = Reader::new(attr_bytes);
                class_sig_idx = ar.u16();
            }
            "InnerClasses" => {
                inner_classes_bytes = Some(attr_bytes);
                let mut ar = Reader::new(attr_bytes);
                if let Some(cnt) = ar.u16() {
                    for _ in 0..cnt {
                        let (Some(ic), Some(oc), Some(sn), Some(fl)) =
                            (ar.u16(), ar.u16(), ar.u16(), ar.u16())
                        else {
                            break;
                        };
                        if let Some(inner_name) = cp.class_name(ic) {
                            if !found_self_inner && inner_name.as_ref() == this_name.as_ref() {
                                found_self_inner = true;
                                declared_inner_flags = fl;
                                if sn != 0
                                    && let Some(s) = cp.utf8(sn)
                                {
                                    self_simple_name = Some(Symbol::intern(&s));
                                }
                                if oc != 0
                                    && let Some(o) = cp.class_name(oc)
                                {
                                    enclosing_class = Some(Symbol::intern(&o));
                                }
                            }
                            if oc != 0
                                && sn != 0
                                && cp.class_name(oc).as_deref() == Some(this_name.as_ref())
                                && let Some(s) = cp.utf8(sn)
                            {
                                nested_classes
                                    .insert(Symbol::intern(&s), Symbol::intern(&inner_name));
                            }
                        }
                    }
                }
            }
            "Record" => {
                record_attr_bytes = Some(attr_bytes);
            }
            "PermittedSubclasses" => {
                let mut ar = Reader::new(attr_bytes);
                if let Some(cnt) = ar.u16() {
                    permitted_subclasses.reserve(usize::from(cnt));
                    for _ in 0..cnt {
                        if let Some(idx) = ar.u16()
                            && let Some(name) = cp.class_name(idx)
                        {
                            permitted_subclasses.push(name.into_owned());
                        }
                    }
                }
            }
            "NestHost" => {
                let mut ar = Reader::new(attr_bytes);
                if let Some(idx) = ar.u16()
                    && let Some(name) = cp.class_name(idx)
                {
                    nest_host_attr = Some(Symbol::intern(&name));
                }
            }
            "Deprecated" => ann_flags.deprecated = true,
            "RuntimeVisibleAnnotations" | "RuntimeInvisibleAnnotations" => {
                scan_class_annotations(attr_bytes, &cp, &mut ann_flags);
            }
            _ => {}
        }
    }

    let simple_name = self_simple_name
        .unwrap_or_else(|| Symbol::intern(this_name.rsplit('/').next().unwrap_or(&this_name)));
    let nest_host = nest_host_attr.unwrap_or_else(|| {
        if enclosing_class.is_some()
            && let Some(ic_bytes) = inner_classes_bytes
        {
            resolve_inner_nest_host(ic_bytes, &cp, &this_name)
        } else {
            internal_sym
        }
    });

    // Decode class generic signature (or fallback to raw super_name + interfaces).
    let mut tv_bounds: AHashMap<Symbol, Type> = AHashMap::new();
    let mut type_params: Vec<TypeParamSymbol> = Vec::new();
    let mut super_class = super_name
        .as_deref()
        .map(|s| Type::class_sym(Symbol::intern(s)));
    let mut interfaces: Vec<Type> = Vec::new();
    let mut parsed_sig_ifaces = false;

    if let Some(sig_idx) = class_sig_idx
        && let Some(sig_str) = cp.utf8(sig_idx)
        && let Some((tps, bounds_map, sig_super, sig_ifaces)) =
            Type::parse_class_sig_direct(&sig_str, super_name.is_some())
    {
        type_params = tps;
        tv_bounds = bounds_map;
        if super_name.is_some() {
            super_class = sig_super;
        }
        if !sig_ifaces.is_empty() {
            interfaces = sig_ifaces;
            parsed_sig_ifaces = true;
        }
    }
    if !parsed_sig_ifaces && !iface_indices.is_empty() {
        interfaces.reserve(iface_indices.len());
        for idx in iface_indices {
            if let Some(name) = cp.class_name(idx) {
                interfaces.push(Type::class_sym(Symbol::intern(&name)));
            }
        }
    }

    // Decode Record components (if present) using `tv_bounds`.
    let mut record_components = Vec::new();
    if let Some(rec_bytes) = record_attr_bytes {
        let mut ar = Reader::new(rec_bytes);
        if let Some(cnt) = ar.u16() {
            record_components.reserve(usize::from(cnt));
            for _ in 0..cnt {
                let (Some(n_idx), Some(d_idx), Some(a_cnt)) = (ar.u16(), ar.u16(), ar.u16()) else {
                    break;
                };
                let mut comp_sig_idx: Option<u16> = None;
                for _ in 0..a_cnt {
                    let (Some(an), Some(al)) = (ar.u16(), ar.u32()) else {
                        break;
                    };
                    let Some(ab) = ar.slice(al as usize) else {
                        break;
                    };
                    if cp.utf8(an).as_deref() == Some("Signature") {
                        let mut sr = Reader::new(ab);
                        comp_sig_idx = sr.u16();
                    }
                }
                let ty = comp_sig_idx
                    .and_then(|si| cp.utf8(si))
                    .and_then(|sig| Type::parse_field_sig_direct(&sig, &tv_bounds))
                    .unwrap_or_else(|| {
                        let desc = cp.utf8(d_idx).unwrap_or_default();
                        Type::from_descriptor(&desc)
                    });
                record_components.push(RecordCompSymbol {
                    annotations: Vec::new(),
                    name: cp.utf8(n_idx).unwrap_or_default().into_owned(),
                    ty,
                    span: Span::SYNTHETIC,
                });
            }
        }
    }

    let kind = if (access_flags & 0x2000) != 0 {
        ClassKind::Annotation
    } else if (access_flags & 0x0200) != 0 {
        ClassKind::Interface
    } else if (access_flags & 0x4000) != 0 {
        ClassKind::Enum
    } else if super_name.as_deref() == Some("java/lang/Record") && record_attr_bytes.is_some() {
        ClassKind::Record
    } else {
        ClassKind::Class
    };

    // Pass 2: parse fields directly into `FieldSymbol`.
    r.pos = fields_pos;
    let mut fields = Vec::with_capacity(field_count);
    let mut enum_constants = Vec::new();
    for _ in 0..field_count {
        let f_flags = r.u16()?;
        let name_idx = r.u16()?;
        let desc_idx = r.u16()?;
        let attr_count = usize::from(r.u16()?);
        let mut sig_idx: Option<u16> = None;
        let mut const_idx: Option<u16> = None;
        let mut deprecated = false;
        let mut has_native = false;
        for _ in 0..attr_count {
            let attr_name_idx = r.u16()?;
            let attr_len = r.u32()? as usize;
            let attr_bytes = r.slice(attr_len)?;
            let Some(attr_name) = cp.utf8(attr_name_idx) else {
                continue;
            };
            match attr_name.as_ref() {
                "Signature" => {
                    let mut ar = Reader::new(attr_bytes);
                    sig_idx = ar.u16();
                }
                "ConstantValue" => {
                    let mut ar = Reader::new(attr_bytes);
                    const_idx = ar.u16();
                }
                "Deprecated" => deprecated = true,
                "RuntimeVisibleAnnotations" | "RuntimeInvisibleAnnotations" => {
                    scan_field_annotations(attr_bytes, &cp, &mut deprecated, &mut has_native);
                }
                _ => {}
            }
        }
        let desc = cp.utf8(desc_idx).unwrap_or_default();
        let signature = sig_idx.and_then(|si| cp.utf8(si));
        let ty = Type::binary_field_type(&desc, signature.as_deref(), &tv_bounds);
        let const_value = const_idx
            .and_then(|ci| cp.const_value(ci))
            .map(|cv| match cv {
                BinaryConstValue::Int(v) => match ty {
                    Type::Primitive(PrimitiveKind::Boolean) => ConstValue::Bool(v != 0),
                    Type::Primitive(PrimitiveKind::Byte) =>
                    {
                        #[expect(
                            clippy::cast_possible_truncation,
                            reason = "JVM ConstantValue stores byte as int"
                        )]
                        ConstValue::Byte(v as i8)
                    }
                    Type::Primitive(PrimitiveKind::Short) =>
                    {
                        #[expect(
                            clippy::cast_possible_truncation,
                            reason = "JVM ConstantValue stores short as int"
                        )]
                        ConstValue::Short(v as i16)
                    }
                    Type::Primitive(PrimitiveKind::Char) =>
                    {
                        #[expect(
                            clippy::cast_possible_truncation,
                            clippy::cast_sign_loss,
                            reason = "JVM ConstantValue stores char as int"
                        )]
                        ConstValue::Char(v as u16)
                    }
                    _ => ConstValue::Int(v),
                },
                BinaryConstValue::Long(v) => ConstValue::Long(v),
                BinaryConstValue::Float(v) => ConstValue::Float(v),
                BinaryConstValue::Double(v) => ConstValue::Double(v),
                BinaryConstValue::String(s) => ConstValue::String(s),
            });
        let f_name = cp.utf8(name_idx).unwrap_or_default();
        if (f_flags & 0x4000) != 0 {
            enum_constants.push(f_name.as_ref().to_string());
        }
        fields.push(FieldSymbol {
            owner: internal_sym,
            name: Symbol::intern(&f_name),
            ty,
            access_flags: f_flags,
            const_value,
            deprecated,
            has_initializer: true,
            has_native_annotation: has_native,
            span: Span::SYNTHETIC,
        });
    }

    // Pass 3: parse methods directly into `MethodSymbol`.
    r.pos = methods_pos;
    let binary_needs_outer_this = enclosing_class.is_some()
        && (declared_inner_flags & 0x0008) == 0
        && kind == ClassKind::Class;
    let mut methods = Vec::with_capacity(method_count);
    for _ in 0..method_count {
        let m_flags = r.u16()?;
        let name_idx = r.u16()?;
        let desc_idx = r.u16()?;
        let attr_count = usize::from(r.u16()?);
        let m_name = cp.utf8(name_idx).unwrap_or_default();
        if m_name.as_ref() == "<clinit>" {
            skip_attributes(&mut r, attr_count)?;
            continue;
        }
        let mut sig_idx: Option<u16> = None;
        let mut exceptions_bytes: Option<&[u8]> = None;
        let mut param_names = Vec::new();
        let mut has_default_value = false;
        let mut deprecated = false;
        let mut safe_varargs = false;
        let mut is_polymorphic_signature = false;
        for _ in 0..attr_count {
            let attr_name_idx = r.u16()?;
            let attr_len = r.u32()? as usize;
            let attr_bytes = r.slice(attr_len)?;
            let Some(attr_name) = cp.utf8(attr_name_idx) else {
                continue;
            };
            match attr_name.as_ref() {
                "Signature" => {
                    let mut ar = Reader::new(attr_bytes);
                    sig_idx = ar.u16();
                }
                "Exceptions" => {
                    exceptions_bytes = Some(attr_bytes);
                }
                "MethodParameters" => {
                    let mut ar = Reader::new(attr_bytes);
                    if let Some(cnt) = ar.u8() {
                        param_names.reserve(usize::from(cnt));
                        for _ in 0..cnt {
                            if let Some(p_idx) = ar.u16() {
                                let _p_flags = ar.u16();
                                let pname = if p_idx == 0 {
                                    String::new()
                                } else {
                                    cp.utf8(p_idx).unwrap_or_default().into_owned()
                                };
                                param_names.push(pname);
                            }
                        }
                    }
                }
                "AnnotationDefault" => has_default_value = true,
                "Deprecated" => deprecated = true,
                "RuntimeVisibleAnnotations" | "RuntimeInvisibleAnnotations" => {
                    scan_method_annotations(
                        attr_bytes,
                        &cp,
                        &mut deprecated,
                        &mut safe_varargs,
                        &mut is_polymorphic_signature,
                    );
                }
                _ => {}
            }
        }

        let parse_exceptions = |eb: Option<&[u8]>| -> Vec<Type> {
            let Some(bytes) = eb else {
                return Vec::new();
            };
            let mut ar = Reader::new(bytes);
            let Some(cnt) = ar.u16() else {
                return Vec::new();
            };
            let mut out = Vec::with_capacity(usize::from(cnt));
            for _ in 0..cnt {
                if let Some(idx) = ar.u16()
                    && let Some(exc) = cp.class_name(idx)
                {
                    out.push(Type::class_sym(Symbol::intern(&exc)));
                }
            }
            out
        };

        let m_desc = cp.utf8(desc_idx).unwrap_or_default();
        let (m_type_params, params, return_type, throws) = if let Some(si) = sig_idx
            && let Some(sig_str) = cp.utf8(si)
            && let Some((tps, ps, rt, th)) = Type::parse_method_sig_direct(
                &sig_str,
                &m_desc,
                m_name.as_ref() == "<init>" && binary_needs_outer_this,
                &tv_bounds,
            ) {
            let throws = if th.is_empty() {
                parse_exceptions(exceptions_bytes)
            } else {
                th
            };
            (tps, ps, rt, throws)
        } else if let Some((mut ps, rt)) = Type::parse_method_descriptor_direct(&m_desc) {
            if m_name.as_ref() == "<init>"
                && binary_needs_outer_this
                && ps.first().is_some_and(
                    |p| matches!(p, Type::Class(ct) if Some(ct.internal_name) == enclosing_class),
                )
            {
                ps.remove(0);
            }
            let throws = parse_exceptions(exceptions_bytes);
            (Vec::new(), ps, rt, throws)
        } else {
            (Vec::new(), Vec::new(), Type::Void, Vec::new())
        };

        let is_polymorphic_signature =
            is_polymorphic_signature || is_jvms_polymorphic_signature(&this_name, m_flags, &m_desc);

        methods.push(MethodSymbol {
            owner: internal_sym,
            name: Symbol::intern(&m_name),
            type_params: m_type_params,
            params,
            param_names,
            return_type,
            throws,
            access_flags: m_flags,
            descriptor: Symbol::intern(&m_desc),
            override_span: None,
            has_default_value,
            deprecated,
            safe_varargs,
            is_polymorphic_signature,
            span: Span::SYNTHETIC,
        });
    }

    let mut source_modifiers = ModifierFlags::EMPTY;
    if (declared_inner_flags & 0x0001) != 0 {
        source_modifiers.insert(ModifierFlags::PUBLIC);
    }
    if (declared_inner_flags & 0x0002) != 0 {
        source_modifiers.insert(ModifierFlags::PRIVATE);
    }
    if (declared_inner_flags & 0x0004) != 0 {
        source_modifiers.insert(ModifierFlags::PROTECTED);
    }
    if (declared_inner_flags & 0x0008) != 0 {
        source_modifiers.insert(ModifierFlags::STATIC);
    }
    if (declared_inner_flags & 0x0010) != 0 {
        source_modifiers.insert(ModifierFlags::FINAL);
    }
    if (declared_inner_flags & 0x0400) != 0 {
        source_modifiers.insert(ModifierFlags::ABSTRACT);
    }
    if !permitted_subclasses.is_empty() {
        source_modifiers.insert(ModifierFlags::SEALED);
    }

    let mut cls = ClassSymbol {
        internal_name: internal_sym,
        simple_name,
        package,
        enclosing_class,
        nest_host,
        kind,
        access_flags,
        source_modifiers,
        is_source: false,
        file_id: FileId::SYNTHETIC,
        span: Span::SYNTHETIC,
        name_span: Span::SYNTHETIC,
        type_params,
        super_class,
        interfaces,
        permitted_subclasses,
        fields,
        methods,
        record_components,
        nested_classes,
        enum_constants,
        enum_has_bodyless_constant: false,
        is_compact_source: false,
        is_in_static_context: (declared_inner_flags & 0x0008) != 0,
        is_diamond_anon: false,
        deprecated: ann_flags.deprecated,
        has_functional_interface_annotation: ann_flags.has_functional_interface,
        documented: ann_flags.documented,
        inherited: ann_flags.inherited,
        repeatable_container: ann_flags.repeatable_container,
        annotation_targets: ann_flags.annotation_targets,
        retention: ann_flags.retention,
        module_name,
        method_index: AHashMap::new(),
        field_index: AHashMap::new(),
        members_indexed: false,
    };
    cls.rebuild_member_indices();
    Some(cls)
}

// JVMS 4.1. Input versions are bounded by the compiler, not the requested output
// target. Preview class files require the OpenJDK backend.
fn read_class_version(reader: &mut Reader<'_>) -> Option<u16> {
    let minor = reader.u16()?;
    let major = reader.u16()?;
    let max = crate::SourceVersion::Java25
        .default_target()
        .class_file_version()
        .major();
    ((45..=max).contains(&major) && (major < 56 || minor == 0)).then_some(major)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::attributes::{
        Attribute, Exports, ExportsFlags, InnerClass, MethodParameter, MethodParameterAccessFlags,
        ModuleAccessFlags, ModuleAttribute, NestedClassAccessFlags, Opens, OpensFlags, Provides,
        Record, Requires, RequiresFlags,
    };
    use ristretto_classfile::{ClassFile, Field, FieldAccessFlags, Method, MethodAccessFlags};

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "constructs synthetic classfile exercising all binary metadata attributes in one pass"
    )]
    fn test_parse_invalid_truncated_and_mutf8_and_module_attributes() {
        // Invalid magic and empty/truncated inputs return None safely.
        assert!(BinaryClassInfo::parse(b"NOTCLASS", None).is_none());
        assert!(BinaryClassInfo::parse(&[0xCA, 0xFE, 0xBA, 0xBE], None).is_none());

        // Build a classfile exercising MUTF-8 non-ASCII strings, Record, Sealed, NestHost,
        // NestMembers, InnerClasses, Field ConstantValue + Signature, Method Signature + Exceptions + MethodParameters.
        let mut cf = ClassFile::default();
        let this_idx = cf.constant_pool.add_class("pkg/Full").expect("this");
        let super_idx = cf
            .constant_pool
            .add_class("java/lang/Record")
            .expect("super");
        let iface_idx = cf
            .constant_pool
            .add_class("java/io/Serializable")
            .expect("iface");
        let sig_attr = cf.constant_pool.add_utf8("Signature").expect("sig");
        let cls_sig = cf
            .constant_pool
            .add_utf8("<T:Ljava/lang/Object;>Ljava/lang/Record;")
            .expect("csig");
        let fld_name = cf.constant_pool.add_utf8("GREETING").expect("fname");
        let fld_desc = cf
            .constant_pool
            .add_utf8("Ljava/lang/String;")
            .expect("fdesc");
        let cv_attr = cf.constant_pool.add_utf8("ConstantValue").expect("cv");
        let non_ascii = cf
            .constant_pool
            .add_string("caf\u{00E9}\u{0000}\u{1F600}")
            .expect("str");
        let m_name = cf.constant_pool.add_utf8("run").expect("mname");
        let m_desc = cf
            .constant_pool
            .add_utf8("(Ljava/lang/Object;)V")
            .expect("mdesc");
        let exc_attr = cf.constant_pool.add_utf8("Exceptions").expect("exc");
        let io_exc = cf
            .constant_pool
            .add_class("java/io/IOException")
            .expect("ioexc");
        let mp_attr = cf.constant_pool.add_utf8("MethodParameters").expect("mp");
        let param_name = cf.constant_pool.add_utf8("arg0").expect("p0");
        let rec_attr = cf.constant_pool.add_utf8("Record").expect("rec");
        let comp_name = cf.constant_pool.add_utf8("value").expect("cname");
        let comp_sig = cf.constant_pool.add_utf8("TT;").expect("csig2");
        let ps_attr = cf
            .constant_pool
            .add_utf8("PermittedSubclasses")
            .expect("ps");
        let sub_cls = cf.constant_pool.add_class("pkg/Sub").expect("sub");
        let nest_host_attr = cf.constant_pool.add_utf8("NestHost").expect("nh");
        let nest_members_attr = cf.constant_pool.add_utf8("NestMembers").expect("nm");
        let ic_attr = cf.constant_pool.add_utf8("InnerClasses").expect("ic");
        let inner_name = cf.constant_pool.add_utf8("Sub").expect("in");

        cf.this_class = this_idx;
        cf.super_class = super_idx;
        cf.interfaces.push(iface_idx);
        cf.fields.push(Field {
            access_flags: FieldAccessFlags::PUBLIC
                | FieldAccessFlags::STATIC
                | FieldAccessFlags::FINAL,
            name_index: fld_name,
            descriptor_index: fld_desc,
            field_type: ristretto_classfile::FieldType::Object("java/lang/String".into()),
            attributes: vec![
                Attribute::ConstantValue {
                    name_index: cv_attr,
                    constant_value_index: non_ascii,
                },
                Attribute::Signature {
                    name_index: sig_attr,
                    signature_index: comp_sig,
                },
                Attribute::Deprecated {
                    name_index: cf.constant_pool.add_utf8("Deprecated").expect("dep"),
                },
            ],
        });
        cf.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: m_name,
            descriptor_index: m_desc,
            attributes: vec![
                Attribute::Signature {
                    name_index: sig_attr,
                    signature_index: m_desc,
                },
                Attribute::Exceptions {
                    name_index: exc_attr,
                    exception_indexes: vec![io_exc],
                },
                Attribute::MethodParameters {
                    name_index: mp_attr,
                    parameters: vec![MethodParameter {
                        name_index: param_name,
                        access_flags: MethodParameterAccessFlags::empty(),
                    }],
                },
            ],
        });
        cf.attributes.push(Attribute::Signature {
            name_index: sig_attr,
            signature_index: cls_sig,
        });
        cf.attributes.push(Attribute::Record {
            name_index: rec_attr,
            records: vec![Record {
                name_index: comp_name,
                descriptor_index: fld_desc,
                attributes: vec![Attribute::Signature {
                    name_index: sig_attr,
                    signature_index: comp_sig,
                }],
            }],
        });
        cf.attributes.push(Attribute::PermittedSubclasses {
            name_index: ps_attr,
            class_indexes: vec![sub_cls],
        });
        cf.attributes.push(Attribute::NestHost {
            name_index: nest_host_attr,
            host_class_index: this_idx,
        });
        cf.attributes.push(Attribute::NestMembers {
            name_index: nest_members_attr,
            class_indexes: vec![sub_cls],
        });
        cf.attributes.push(Attribute::InnerClasses {
            name_index: ic_attr,
            classes: vec![InnerClass {
                class_info_index: sub_cls,
                outer_class_info_index: this_idx,
                name_index: inner_name,
                access_flags: NestedClassAccessFlags::PUBLIC | NestedClassAccessFlags::STATIC,
            }],
        });

        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes).expect("encode");
        let parsed = BinaryClassInfo::parse(&bytes, Some("demo.mod".to_string())).expect("parse");
        assert_eq!(parsed.interfaces, vec!["java/io/Serializable"]);
        assert_eq!(parsed.permitted_subclasses, vec!["pkg/Sub"]);
        assert_eq!(parsed.nest_host.as_deref(), Some("pkg/Full"));
        assert_eq!(parsed.nest_members, vec!["pkg/Sub"]);
        assert_eq!(parsed.record_components.len(), 1);
        assert_eq!(
            parsed.record_components[0].signature.as_deref(),
            Some("TT;")
        );
        assert_eq!(parsed.inner_classes.len(), 1);
        assert!(matches!(
            parsed.fields[0].constant_value,
            Some(BinaryConstValue::String(_))
        ));
        assert_eq!(parsed.methods[0].exceptions, vec!["java/io/IOException"]);
        assert_eq!(parsed.methods[0].param_names, vec!["arg0".to_string()]);

        // Module attribute with requires, qualified exports, qualified opens, uses, and provides.
    }

    #[test]
    fn test_parse_module_and_raw_cp_edge_cases() {
        let mut mcf = ClassFile::default();
        let mod_cls = mcf.constant_pool.add_class("module-info").expect("mcls");
        let mod_attr = mcf.constant_pool.add_utf8("Module").expect("mattr");
        let mod_name = mcf.constant_pool.add_module("my.mod").expect("mname");
        let req_mod = mcf.constant_pool.add_module("java.base").expect("req");
        let exp_pkg = mcf.constant_pool.add_package("my/exp").expect("exp");
        let target_mod = mcf.constant_pool.add_module("my.friend").expect("tgt");
        let open_pkg = mcf.constant_pool.add_package("my/open").expect("open");
        let svc_cls = mcf.constant_pool.add_class("my/Service").expect("svc");
        let impl_cls = mcf.constant_pool.add_class("my/ServiceImpl").expect("impl");
        mcf.this_class = mod_cls;
        mcf.attributes.push(Attribute::Module {
            name_index: mod_attr,
            module: Box::new(ModuleAttribute {
                module_name_index: mod_name,
                flags: ModuleAccessFlags::empty(),
                version_index: 0,
                requires: vec![Requires {
                    index: req_mod,
                    flags: RequiresFlags::TRANSITIVE,
                    version_index: 0,
                }],
                exports: vec![Exports {
                    index: exp_pkg,
                    flags: ExportsFlags::empty(),
                    to_index: vec![target_mod],
                }],
                opens: vec![Opens {
                    index: open_pkg,
                    flags: OpensFlags::empty(),
                    to_index: vec![target_mod],
                }],
                uses: vec![svc_cls],
                provides: vec![Provides {
                    index: svc_cls,
                    with_index: vec![impl_cls],
                }],
            }),
        });
        let mut mbytes = Vec::new();
        mcf.to_bytes(&mut mbytes).expect("encode module");
        let mparsed = BinaryClassInfo::parse(&mbytes, None).expect("parse module");
        let minfo = mparsed.module.expect("module info");
        assert_eq!(minfo.name, "my.mod");
        assert_eq!(minfo.requires.len(), 1);
        assert_eq!(minfo.exports[0].to, vec!["my.friend"]);
        assert_eq!(minfo.opens[0].to, vec!["my.friend"]);
        assert_eq!(minfo.uses, vec!["my/Service"]);
        assert_eq!(
            minfo.provides,
            vec![("my/Service".to_string(), vec!["my/ServiceImpl".to_string()])]
        );

        // Exercise RawCp mismatch branches (wrong entry tag / invalid index / unknown annotation tag).
        let cp = RawCp {
            entries: vec![RawCpEntry::Empty, RawCpEntry::Int(7), RawCpEntry::String(1)],
        };
        assert!(cp.utf8(1).is_none());
        assert!(cp.class_name(1).is_none());
        assert!(cp.module_name(1).is_none());
        assert!(cp.package_name(1).is_none());
        assert!(cp.const_value(2).is_none());
        assert!(cp.const_value(0).is_none());
        let mut bad_ann = Vec::new();
        parse_annotations_attr(&[], &cp, &mut bad_ann);
        assert_eq!(bad_ann.len(), 0);
        parse_annotations_attr(&[0, 1], &cp, &mut bad_ann);
        assert_eq!(bad_ann.len(), 0);
        let mut bad_r = Reader::new(b"?");
        assert!(parse_element_value(&mut bad_r, &cp, 0).is_none());

        // Deeply nested annotation array values hit the recursion cap instead of overflowing stack.
        let mut nested = Vec::with_capacity(300 * 3 + 3);
        for _ in 0..300 {
            nested.extend_from_slice(&[b'[', 0, 1]);
        }
        nested.extend_from_slice(&[b'I', 0, 1]);
        let mut deep_parse = Reader::new(&nested);
        assert!(parse_element_value(&mut deep_parse, &cp, 0).is_none());
        let mut deep_skip = Reader::new(&nested);
        assert!(skip_element_value(&mut deep_skip, 0).is_none());
    }

    fn add_meta_annotations(cf: &mut ClassFile<'_>) {
        use ristretto_classfile::attributes::{
            Annotation, AnnotationElement, AnnotationValuePair, Attribute,
        };
        let mut u = |s: &str| cf.constant_pool.add_utf8(s).expect("utf8");
        let rva_attr = u("RuntimeVisibleAnnotations");
        let doc_ty = u("Ljava/lang/annotation/Documented;");
        let inh_ty = u("Ljava/lang/annotation/Inherited;");
        let rep_ty = u("Ljava/lang/annotation/Repeatable;");
        let tgt_ty = u("Ljava/lang/annotation/Target;");
        let retention_desc = u("Ljava/lang/annotation/Retention;");
        let val_k = u("value");
        let extra_k = u("extra");
        let cont_c = u("Lpkg/Container;");
        let et_ty = u("Ljava/lang/annotation/ElementType;");
        let et_v = u("TYPE");
        let policy_desc = u("Ljava/lang/annotation/RetentionPolicy;");
        let policy_val = u("RUNTIME");
        let extra_v = cf.constant_pool.add_integer(1).expect("1");
        cf.attributes.push(Attribute::RuntimeVisibleAnnotations {
            name_index: rva_attr,
            annotations: vec![
                Annotation {
                    type_index: doc_ty,
                    elements: Vec::new(),
                },
                Annotation {
                    type_index: inh_ty,
                    elements: Vec::new(),
                },
                Annotation {
                    type_index: rep_ty,
                    elements: vec![
                        AnnotationValuePair {
                            name_index: extra_k,
                            value: AnnotationElement::Int {
                                const_value_index: extra_v,
                            },
                        },
                        AnnotationValuePair {
                            name_index: val_k,
                            value: AnnotationElement::Class {
                                class_info_index: cont_c,
                            },
                        },
                    ],
                },
                Annotation {
                    type_index: tgt_ty,
                    elements: vec![AnnotationValuePair {
                        name_index: val_k,
                        value: AnnotationElement::Array {
                            values: vec![AnnotationElement::Enum {
                                type_name_index: et_ty,
                                const_name_index: et_v,
                            }],
                        },
                    }],
                },
                Annotation {
                    type_index: retention_desc,
                    elements: vec![AnnotationValuePair {
                        name_index: val_k,
                        value: AnnotationElement::Enum {
                            type_name_index: policy_desc,
                            const_name_index: policy_val,
                        },
                    }],
                },
            ],
        });
    }

    fn build_annotated_nested_class_bytes() -> Vec<u8> {
        use ristretto_classfile::attributes::{Attribute, InnerClass, NestedClassAccessFlags};
        use ristretto_classfile::{ClassAccessFlags, ClassFile};

        let mut cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC
                | ClassAccessFlags::INTERFACE
                | ClassAccessFlags::ABSTRACT
                | ClassAccessFlags::ANNOTATION,
            ..Default::default()
        };
        let leaf = cf.constant_pool.add_class("pkg/Outer$Mid$Leaf").expect("l");
        let mid = cf.constant_pool.add_class("pkg/Outer$Mid").expect("m");
        let outer = cf.constant_pool.add_class("pkg/Outer").expect("o");
        let obj = cf.constant_pool.add_class("java/lang/Object").expect("obj");
        let leaf_sn = cf.constant_pool.add_utf8("Leaf").expect("Leaf");
        let mid_sn = cf.constant_pool.add_utf8("Mid").expect("Mid");
        let ic_attr = cf.constant_pool.add_utf8("InnerClasses").expect("ic");
        cf.this_class = leaf;
        cf.super_class = obj;
        let pub_static = NestedClassAccessFlags::PUBLIC | NestedClassAccessFlags::STATIC;
        cf.attributes.push(Attribute::InnerClasses {
            name_index: ic_attr,
            classes: vec![
                InnerClass {
                    class_info_index: leaf,
                    outer_class_info_index: mid,
                    name_index: leaf_sn,
                    access_flags: pub_static,
                },
                InnerClass {
                    class_info_index: mid,
                    outer_class_info_index: outer,
                    name_index: mid_sn,
                    access_flags: pub_static,
                },
            ],
        });
        add_meta_annotations(&mut cf);
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes).expect("encode");
        bytes
    }

    #[test]
    fn test_parse_class_symbol_annotations_and_pre_java11_nest_host() {
        let bytes = build_annotated_nested_class_bytes();
        let sym = parse_class_symbol(&bytes, Some("my.mod".to_string())).expect("parse");
        assert_eq!(sym.nest_host.as_str(), "pkg/Outer");
        assert!(sym.documented && sym.inherited);
        assert_eq!(sym.repeatable_container.as_deref(), Some("pkg/Container"));
        assert_eq!(
            sym.annotation_targets.as_deref(),
            Some(&["TYPE".to_string()][..])
        );
        assert_eq!(sym.retention.as_deref(), Some("RUNTIME"));
    }

    #[test]
    fn test_jvms_polymorphic_signature_detection() {
        const VARARGS_NATIVE: u16 = 0x0080 | 0x0100;
        assert!(is_jvms_polymorphic_signature(
            "java/lang/invoke/MethodHandle",
            VARARGS_NATIVE | 0x0011,
            "([Ljava/lang/Object;)Ljava/lang/Object;"
        ));
        assert!(is_jvms_polymorphic_signature(
            "java/lang/invoke/VarHandle",
            VARARGS_NATIVE | 0x0011,
            "([Ljava/lang/Object;)V"
        ));
        assert!(is_jvms_polymorphic_signature(
            "java/lang/invoke/VarHandle",
            VARARGS_NATIVE | 0x0011,
            "([Ljava/lang/Object;)Z"
        ));
        // Non-native varargs helper (e.g. invokeWithArguments) is NOT signature-polymorphic.
        assert!(!is_jvms_polymorphic_signature(
            "java/lang/invoke/MethodHandle",
            0x0081,
            "([Ljava/lang/Object;)Ljava/lang/Object;"
        ));
        // Unrelated owner class is NOT signature-polymorphic.
        assert!(!is_jvms_polymorphic_signature(
            "java/lang/Object",
            VARARGS_NATIVE,
            "([Ljava/lang/Object;)Ljava/lang/Object;"
        ));
        // Wrong parameter descriptor is NOT signature-polymorphic.
        assert!(!is_jvms_polymorphic_signature(
            "java/lang/invoke/VarHandle",
            VARARGS_NATIVE,
            "(I[Ljava/lang/Object;)V"
        ));
    }
}
