//! Unified `MethodHandle` and `LambdaForm` graph compiler.
//!
//! Lowers any frozen `MethodHandle` DAG (`DirectMethodHandle` and its `$Constructor`/`$Accessor`/
//! `$StaticAccessor`/`$Special`/`$Interface`/`$EnsureInitialized` subclasses, immutable
//! `DelegatingMethodHandle` wrappers such as `CountingWrapper`/`AsVarargsCollector`/
//! `WrappedMember`/`IntrinsicMethodHandle`, and `BoundMethodHandle`/`SimpleMethodHandle`
//! `LambdaForm`s) into either:
//! - a compile-time constant (`LoweredMh::Constant`),
//! - a direct constructor allocation (`LoweredMh::Constructor`),
//! - a direct single method call (`LoweredMh::DirectMethod`), or
//! - an ephemeral in-memory bytecode thunk (`LoweredMh::SyntheticThunk`) backed by an
//!   [`MhThunkContext`] holding pre-resolved classes, methods, fields, and bound object constants.
//!
//! Because this lowers `MethodHandle`/`LambdaForm` graphs directly rather than intercepting
//! specific bootstrap methods, it optimizes `StringConcatFactory` (JDK 21 and 25+), `ObjectMethods`
//! records, `LambdaMetafactory`, `SwitchBootstraps`, and user `MethodHandle` combinators through a
//! single unified Cranelift Fast-JIT pipeline (both Tier-1 standalone thunks and Tier-2 caller
//! inlining).

#![expect(
    clippy::too_many_lines,
    reason = "recursive MethodHandle/LambdaForm bytecode lowering handles all standard JDK handle shapes"
)]

use super::CompiledClassOwner;
use crate::Thread;
use crate::instruction::check_new_target;
use ahash::AHashMap;
use ristretto_classfile::attributes::{Attribute, Instruction, MaxLocals, MaxStack};
use ristretto_classfile::{
    BaseType, ClassAccessFlags, ClassFile, ConstantPool, FieldType, JAVA_11, JavaStr,
    Method as CfMethod, MethodAccessFlags, ReferenceKind,
};
use ristretto_classloader::{Class, Field, GcObject, InitializationState, Method, Value};
use ristretto_gc::GarbageCollector;
use ristretto_intrinsics::java::lang::invoke::methodhandlenatives::MemberNameFlags;
use ristretto_types::{Assignable, BoxFuture};
use std::sync::Arc;

const MAX_LOWER_DEPTH: usize = 32;
const MAX_LOWER_INSNS: usize = 600;
const MAX_TABLE_SWITCH_CASES: usize = 24;

/// Pre-resolved method entry stored per synthetic constant-pool index:
/// `(referenced_class, declaring_class, method)`.
pub(crate) type ThunkMethodEntry = (Arc<Class>, Arc<Class>, Arc<Method>);

/// Pre-resolved metadata attached to a synthetic `MethodHandle`/`LambdaForm` thunk's
/// [`CompiledClassOwner`].
///
/// Every class, method, field, and constant object recorded here was already access-checked and
/// authorized by `java.lang.invoke` when constructing the source `MethodHandle` graph.
#[derive(Debug)]
pub(crate) struct MhThunkContext {
    /// Synthetic CP index (for `Ldc`/`Ldc_w`) -> `(live non-null ClassHeapValue, gc_type_id)`.
    /// Unloadable thunks store `ClassHeapValue::Unrooted` so `MhThunkContext` never creates a
    /// global GC root that would self-pin the caller's custom `ClassLoader`.
    pub(crate) const_objects: AHashMap<u16, (ristretto_classloader::ClassHeapValue, u32)>,
    /// Synthetic CP `Class` index -> pre-resolved `Arc<Class>` (including hidden/non-public classes).
    pub(crate) classes_by_cp: AHashMap<u16, Arc<Class>>,
    /// Synthetic CP `MethodRef`/`InterfaceMethodRef` index -> pre-resolved
    /// `(referenced_class, declaring_class, method)`.
    pub(crate) methods_by_cp: AHashMap<u16, ThunkMethodEntry>,
    /// Synthetic CP `FieldRef` index -> pre-resolved `(declaring_class, field)`.
    pub(crate) fields_by_cp: AHashMap<u16, (Arc<Class>, Arc<Field>)>,
    /// All classes referenced by this thunk (for `VmInlineProvider` preloading and class unloading).
    pub(crate) referenced_classes: Vec<Arc<Class>>,
    /// True if any embedded constant object or referenced class is unloadable.
    pub(crate) has_unloadable_refs: bool,
}

/// Result of lowering a `MethodHandle` graph for a fixed call-site signature.
pub(crate) enum LoweredMh {
    /// Pure constant value returned with zero side effects.
    Constant { value: Value },
    /// Direct `new T; <init>(args...)` constructor (eligible for `IndyIc::CONSTRUCT_FAST` and
    /// Tier-2 Escape Analysis scalar replacement).
    Constructor {
        target_class: Arc<Class>,
        ctor_method: Arc<Method>,
        type_id: u32,
        alloc_size: u32,
    },
    /// Direct single method call matching the exact call-site signature.
    DirectMethod {
        target_class: Arc<Class>,
        target_method: Arc<Method>,
        has_receiver_null_check: bool,
    },
    /// Ephemeral compiled synthetic `public static` bytecode thunk backed by [`MhThunkContext`].
    SyntheticThunk {
        owner: Arc<CompiledClassOwner>,
        method: Arc<Method>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BasicKind {
    Object,
    Int,
    Long,
    Float,
    Double,
    Void,
}

impl BasicKind {
    fn from_field_type(ft: &FieldType) -> Self {
        match ft {
            FieldType::Base(
                BaseType::Boolean
                | BaseType::Byte
                | BaseType::Char
                | BaseType::Short
                | BaseType::Int,
            ) => Self::Int,
            FieldType::Base(BaseType::Long) => Self::Long,
            FieldType::Base(BaseType::Float) => Self::Float,
            FieldType::Base(BaseType::Double) => Self::Double,
            FieldType::Object(_) | FieldType::Array(_) => Self::Object,
        }
    }

    fn from_opt_field_type(ft: Option<&FieldType>) -> Self {
        ft.map_or(Self::Void, Self::from_field_type)
    }

    fn from_basic_type_val(val: &Value) -> Option<Self> {
        let ord = if let Ok(v) = val.as_i32() {
            v
        } else if let Ok(obj) = val.as_object_ref()
            && obj.class().name() == "java/lang/invoke/LambdaForm$BasicType"
        {
            obj.value("ordinal").ok()?.as_i32().ok()?
        } else {
            return None;
        };
        match ord {
            0 => Some(Self::Object),
            1 => Some(Self::Int),
            2 => Some(Self::Long),
            3 => Some(Self::Float),
            4 => Some(Self::Double),
            5 => Some(Self::Void),
            _ => None,
        }
    }

    const fn local_slots(self) -> u16 {
        match self {
            Self::Long | Self::Double => 2,
            Self::Void => 0,
            Self::Object | Self::Int | Self::Float => 1,
        }
    }

    const fn zero_value(self) -> Value {
        match self {
            Self::Object | Self::Void => Value::Object(None),
            Self::Int => Value::Int(0),
            Self::Long => Value::Long(0),
            Self::Float => Value::Float(0.0),
            Self::Double => Value::Double(0.0),
        }
    }
}

#[derive(Clone)]
enum MhVal {
    Void,
    Const {
        value: Value,
        kind: BasicKind,
    },
    Local {
        slot: u16,
        kind: BasicKind,
    },
    SelectAlternative {
        test_local: u16,
        if_true: Value,
        if_false: Value,
    },
}

impl MhVal {
    const fn kind(&self) -> BasicKind {
        match self {
            Self::Void => BasicKind::Void,
            Self::Const { kind, .. } | Self::Local { kind, .. } => *kind,
            Self::SelectAlternative { .. } => BasicKind::Object,
        }
    }
}

#[derive(Clone, Copy)]
enum BranchKind {
    Ifeq,
    IfIcmpne,
    Iflt,
    Goto,
}

struct PendingBranch {
    insn_idx: usize,
    label_id: usize,
    kind: BranchKind,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "emitter tracks independent unloadable-class, unrooted-constant, and side-effect flags"
)]
struct MhEmitter<'a> {
    thread: &'a Arc<Thread>,
    allow_unloadable: bool,
    unrooted_const_objects: bool,
    pool: ConstantPool<'static>,
    code: Vec<Instruction>,
    next_local: u16,
    labels: Vec<Option<usize>>,
    pending_branches: Vec<PendingBranch>,
    const_objects: AHashMap<u16, (ristretto_classloader::ClassHeapValue, u32)>,
    const_obj_dedup: AHashMap<usize, u16>,
    classes_by_cp: AHashMap<u16, Arc<Class>>,
    class_cp_dedup: AHashMap<usize, u16>,
    methods_by_cp: AHashMap<u16, ThunkMethodEntry>,
    method_cp_dedup: AHashMap<(usize, usize, usize, bool), u16>,
    fields_by_cp: AHashMap<u16, (Arc<Class>, Arc<Field>)>,
    field_cp_dedup: AHashMap<(usize, usize), u16>,
    referenced_classes: Vec<Arc<Class>>,
    referenced_class_ptrs: ahash::AHashSet<usize>,
    has_unloadable_refs: bool,
    has_side_effect: bool,
    const_tag_counter: u32,
}

impl<'a> MhEmitter<'a> {
    fn new(
        thread: &'a Arc<Thread>,
        allow_unloadable: bool,
        unrooted_const_objects: bool,
        param_types: &[FieldType],
    ) -> crate::Result<(Self, Vec<MhVal>)> {
        let mut pool = ConstantPool::default();
        let _ = pool.add_class("java/lang/invoke/MhThunk")?;
        let _ = pool.add_class("java/lang/Object")?;

        let mut next_local: u16 = 0;
        let mut param_vals = Vec::with_capacity(param_types.len());
        for ft in param_types {
            let kind = BasicKind::from_field_type(ft);
            param_vals.push(MhVal::Local {
                slot: next_local,
                kind,
            });
            next_local = next_local.saturating_add(kind.local_slots());
        }
        let emitter = Self {
            thread,
            allow_unloadable,
            unrooted_const_objects,
            pool,
            code: Vec::with_capacity(64),
            next_local,
            labels: Vec::new(),
            pending_branches: Vec::new(),
            const_objects: AHashMap::default(),
            const_obj_dedup: AHashMap::default(),
            classes_by_cp: AHashMap::default(),
            class_cp_dedup: AHashMap::default(),
            methods_by_cp: AHashMap::default(),
            method_cp_dedup: AHashMap::default(),
            fields_by_cp: AHashMap::default(),
            field_cp_dedup: AHashMap::default(),
            referenced_classes: Vec::new(),
            referenced_class_ptrs: ahash::AHashSet::default(),
            has_unloadable_refs: false,
            has_side_effect: false,
            const_tag_counter: 0,
        };
        Ok((emitter, param_vals))
    }

    fn alloc_local(&mut self, kind: BasicKind) -> Option<u16> {
        let slots = kind.local_slots();
        let slot = self.next_local;
        let next = slot.checked_add(slots)?;
        self.next_local = next;
        Some(slot)
    }

    fn new_label(&mut self) -> usize {
        let id = self.labels.len();
        self.labels.push(None);
        id
    }

    fn bind_label(&mut self, label_id: usize) {
        if let Some(slot) = self.labels.get_mut(label_id) {
            *slot = Some(self.code.len());
        }
    }

    fn emit_branch(&mut self, kind: BranchKind, label_id: usize) {
        let insn_idx = self.code.len();
        let placeholder = match kind {
            BranchKind::Ifeq => Instruction::Ifeq(0),
            BranchKind::IfIcmpne => Instruction::If_icmpne(0),
            BranchKind::Iflt => Instruction::Iflt(0),
            BranchKind::Goto => Instruction::Goto(0),
        };
        self.code.push(placeholder);
        self.pending_branches.push(PendingBranch {
            insn_idx,
            label_id,
            kind,
        });
    }

    fn track_class(&mut self, cls: &Arc<Class>) -> bool {
        if cls.is_unloadable() {
            if !self.allow_unloadable {
                return false;
            }
            self.has_unloadable_refs = true;
        }
        let ptr = Arc::as_ptr(cls) as usize;
        if self.referenced_class_ptrs.insert(ptr) {
            self.referenced_classes.push(cls.clone());
        }
        true
    }

    fn add_class_cp(&mut self, cls: &Arc<Class>) -> Option<u16> {
        if !self.track_class(cls) {
            return None;
        }
        let ptr = Arc::as_ptr(cls) as usize;
        if let Some(&idx) = self.class_cp_dedup.get(&ptr) {
            return Some(idx);
        }
        let cp_idx = self.pool.add_class(cls.name()).ok()?;
        self.class_cp_dedup.insert(ptr, cp_idx);
        self.classes_by_cp.insert(cp_idx, cls.clone());
        Some(cp_idx)
    }

    fn add_method_cp(
        &mut self,
        referenced: &Arc<Class>,
        declaring: &Arc<Class>,
        method: &Arc<Method>,
        is_interface: bool,
    ) -> Option<u16> {
        if !self.track_class(referenced) || !self.track_class(declaring) {
            return None;
        }
        let key = (
            Arc::as_ptr(referenced) as usize,
            Arc::as_ptr(declaring) as usize,
            Arc::as_ptr(method) as usize,
            is_interface,
        );
        if let Some(&idx) = self.method_cp_dedup.get(&key) {
            return Some(idx);
        }
        let class_cp = self.add_class_cp(referenced)?;
        let cp_idx = if is_interface {
            self.pool
                .add_interface_method_ref(class_cp, method.name(), method.descriptor())
                .ok()?
        } else {
            self.pool
                .add_method_ref(class_cp, method.name(), method.descriptor())
                .ok()?
        };
        self.method_cp_dedup.insert(key, cp_idx);
        self.methods_by_cp.insert(
            cp_idx,
            (referenced.clone(), declaring.clone(), method.clone()),
        );
        Some(cp_idx)
    }

    fn add_field_cp(&mut self, declaring: &Arc<Class>, field: &Arc<Field>) -> Option<u16> {
        if !self.track_class(declaring) {
            return None;
        }
        let key = (Arc::as_ptr(declaring) as usize, Arc::as_ptr(field) as usize);
        if let Some(&idx) = self.field_cp_dedup.get(&key) {
            return Some(idx);
        }
        let class_cp = self.add_class_cp(declaring)?;
        let desc = field.field_type().descriptor();
        let cp_idx = self
            .pool
            .add_field_ref(class_cp, field.name(), &desc)
            .ok()?;
        self.field_cp_dedup.insert(key, cp_idx);
        self.fields_by_cp
            .insert(cp_idx, (declaring.clone(), field.clone()));
        Some(cp_idx)
    }

    fn add_const_object(&mut self, obj: &GcObject) -> Option<u16> {
        let header_addr = obj.header_ptr() as usize;
        if header_addr == 0 {
            return None;
        }
        let obj_cls = obj.object_class().ok()?;
        if !self.track_class(&obj_cls) {
            return None;
        }
        let tid = obj.type_id();
        if let Some(&idx) = self.const_obj_dedup.get(&header_addr) {
            return Some(idx);
        }
        let tag = self.const_tag_counter;
        self.const_tag_counter = self.const_tag_counter.wrapping_add(1);
        let placeholder = format!("__mh_const_{tag}");
        let cp_idx = self.pool.add_string(&placeholder).ok()?;
        self.const_obj_dedup.insert(header_addr, cp_idx);
        let chv = ristretto_classloader::ClassHeapValue::from_value(
            self.unrooted_const_objects,
            Value::Object(Some(obj.clone())),
        );
        self.const_objects.insert(cp_idx, (chv, tid));
        Some(cp_idx)
    }

    fn emit_ldc(&mut self, cp_idx: u16) {
        if let Ok(b) = u8::try_from(cp_idx) {
            self.code.push(Instruction::Ldc(b));
        } else {
            self.code.push(Instruction::Ldc_w(cp_idx));
        }
    }

    fn emit_int_const(&mut self, v: i32) -> Option<()> {
        match v {
            -1 => self.code.push(Instruction::Iconst_m1),
            0 => self.code.push(Instruction::Iconst_0),
            1 => self.code.push(Instruction::Iconst_1),
            2 => self.code.push(Instruction::Iconst_2),
            3 => self.code.push(Instruction::Iconst_3),
            4 => self.code.push(Instruction::Iconst_4),
            5 => self.code.push(Instruction::Iconst_5),
            -128..=127 => {
                let b = i8::try_from(v).ok()?;
                self.code.push(Instruction::Bipush(b));
            }
            -32768..=32767 => {
                let s = i16::try_from(v).ok()?;
                self.code.push(Instruction::Sipush(s));
            }
            _ => {
                let idx = self.pool.add_integer(v).ok()?;
                self.emit_ldc(idx);
            }
        }
        Some(())
    }

    fn emit_load_local(&mut self, slot: u16, kind: BasicKind) {
        match (kind, slot) {
            (BasicKind::Int, 0) => self.code.push(Instruction::Iload_0),
            (BasicKind::Int, 1) => self.code.push(Instruction::Iload_1),
            (BasicKind::Int, 2) => self.code.push(Instruction::Iload_2),
            (BasicKind::Int, 3) => self.code.push(Instruction::Iload_3),
            (BasicKind::Int, s) => {
                if let Ok(b) = u8::try_from(s) {
                    self.code.push(Instruction::Iload(b));
                } else {
                    self.code.push(Instruction::Iload_w(s));
                }
            }
            (BasicKind::Long, 0) => self.code.push(Instruction::Lload_0),
            (BasicKind::Long, 1) => self.code.push(Instruction::Lload_1),
            (BasicKind::Long, 2) => self.code.push(Instruction::Lload_2),
            (BasicKind::Long, 3) => self.code.push(Instruction::Lload_3),
            (BasicKind::Long, s) => {
                if let Ok(b) = u8::try_from(s) {
                    self.code.push(Instruction::Lload(b));
                } else {
                    self.code.push(Instruction::Lload_w(s));
                }
            }
            (BasicKind::Float, 0) => self.code.push(Instruction::Fload_0),
            (BasicKind::Float, 1) => self.code.push(Instruction::Fload_1),
            (BasicKind::Float, 2) => self.code.push(Instruction::Fload_2),
            (BasicKind::Float, 3) => self.code.push(Instruction::Fload_3),
            (BasicKind::Float, s) => {
                if let Ok(b) = u8::try_from(s) {
                    self.code.push(Instruction::Fload(b));
                } else {
                    self.code.push(Instruction::Fload_w(s));
                }
            }
            (BasicKind::Double, 0) => self.code.push(Instruction::Dload_0),
            (BasicKind::Double, 1) => self.code.push(Instruction::Dload_1),
            (BasicKind::Double, 2) => self.code.push(Instruction::Dload_2),
            (BasicKind::Double, 3) => self.code.push(Instruction::Dload_3),
            (BasicKind::Double, s) => {
                if let Ok(b) = u8::try_from(s) {
                    self.code.push(Instruction::Dload(b));
                } else {
                    self.code.push(Instruction::Dload_w(s));
                }
            }
            (BasicKind::Object, 0) => self.code.push(Instruction::Aload_0),
            (BasicKind::Object, 1) => self.code.push(Instruction::Aload_1),
            (BasicKind::Object, 2) => self.code.push(Instruction::Aload_2),
            (BasicKind::Object, 3) => self.code.push(Instruction::Aload_3),
            (BasicKind::Object, s) => {
                if let Ok(b) = u8::try_from(s) {
                    self.code.push(Instruction::Aload(b));
                } else {
                    self.code.push(Instruction::Aload_w(s));
                }
            }
            (BasicKind::Void, _) => {}
        }
    }

    fn emit_store_local(&mut self, slot: u16, kind: BasicKind) {
        match (kind, slot) {
            (BasicKind::Int, 0) => self.code.push(Instruction::Istore_0),
            (BasicKind::Int, 1) => self.code.push(Instruction::Istore_1),
            (BasicKind::Int, 2) => self.code.push(Instruction::Istore_2),
            (BasicKind::Int, 3) => self.code.push(Instruction::Istore_3),
            (BasicKind::Int, s) => {
                if let Ok(b) = u8::try_from(s) {
                    self.code.push(Instruction::Istore(b));
                } else {
                    self.code.push(Instruction::Istore_w(s));
                }
            }
            (BasicKind::Long, 0) => self.code.push(Instruction::Lstore_0),
            (BasicKind::Long, 1) => self.code.push(Instruction::Lstore_1),
            (BasicKind::Long, 2) => self.code.push(Instruction::Lstore_2),
            (BasicKind::Long, 3) => self.code.push(Instruction::Lstore_3),
            (BasicKind::Long, s) => {
                if let Ok(b) = u8::try_from(s) {
                    self.code.push(Instruction::Lstore(b));
                } else {
                    self.code.push(Instruction::Lstore_w(s));
                }
            }
            (BasicKind::Float, 0) => self.code.push(Instruction::Fstore_0),
            (BasicKind::Float, 1) => self.code.push(Instruction::Fstore_1),
            (BasicKind::Float, 2) => self.code.push(Instruction::Fstore_2),
            (BasicKind::Float, 3) => self.code.push(Instruction::Fstore_3),
            (BasicKind::Float, s) => {
                if let Ok(b) = u8::try_from(s) {
                    self.code.push(Instruction::Fstore(b));
                } else {
                    self.code.push(Instruction::Fstore_w(s));
                }
            }
            (BasicKind::Double, 0) => self.code.push(Instruction::Dstore_0),
            (BasicKind::Double, 1) => self.code.push(Instruction::Dstore_1),
            (BasicKind::Double, 2) => self.code.push(Instruction::Dstore_2),
            (BasicKind::Double, 3) => self.code.push(Instruction::Dstore_3),
            (BasicKind::Double, s) => {
                if let Ok(b) = u8::try_from(s) {
                    self.code.push(Instruction::Dstore(b));
                } else {
                    self.code.push(Instruction::Dstore_w(s));
                }
            }
            (BasicKind::Object, 0) => self.code.push(Instruction::Astore_0),
            (BasicKind::Object, 1) => self.code.push(Instruction::Astore_1),
            (BasicKind::Object, 2) => self.code.push(Instruction::Astore_2),
            (BasicKind::Object, 3) => self.code.push(Instruction::Astore_3),
            (BasicKind::Object, s) => {
                if let Ok(b) = u8::try_from(s) {
                    self.code.push(Instruction::Astore(b));
                } else {
                    self.code.push(Instruction::Astore_w(s));
                }
            }
            (BasicKind::Void, _) => {}
        }
    }

    fn push_val(&mut self, val: &MhVal, expected: BasicKind) -> Option<()> {
        match val {
            MhVal::Void => {
                if expected != BasicKind::Void {
                    return None;
                }
                Some(())
            }
            MhVal::Local { slot, kind } => {
                if *kind != expected {
                    return None;
                }
                self.emit_load_local(*slot, *kind);
                Some(())
            }
            MhVal::Const { value, kind } => {
                if *kind != expected {
                    return None;
                }
                match (expected, value) {
                    (BasicKind::Void, _) => Some(()),
                    (BasicKind::Int, Value::Int(v)) => self.emit_int_const(*v),
                    (BasicKind::Long, Value::Long(v)) => {
                        match *v {
                            0 => self.code.push(Instruction::Lconst_0),
                            1 => self.code.push(Instruction::Lconst_1),
                            _ => {
                                let idx = self.pool.add_long(*v).ok()?;
                                self.code.push(Instruction::Ldc2_w(idx));
                            }
                        }
                        Some(())
                    }
                    (BasicKind::Float, Value::Float(v)) => {
                        if v.to_bits() == 0.0f32.to_bits() {
                            self.code.push(Instruction::Fconst_0);
                        } else if v.to_bits() == 1.0f32.to_bits() {
                            self.code.push(Instruction::Fconst_1);
                        } else if v.to_bits() == 2.0f32.to_bits() {
                            self.code.push(Instruction::Fconst_2);
                        } else {
                            let idx = self.pool.add_float(*v).ok()?;
                            self.emit_ldc(idx);
                        }
                        Some(())
                    }
                    (BasicKind::Double, Value::Double(v)) => {
                        if v.to_bits() == 0.0f64.to_bits() {
                            self.code.push(Instruction::Dconst_0);
                        } else if v.to_bits() == 1.0f64.to_bits() {
                            self.code.push(Instruction::Dconst_1);
                        } else {
                            let idx = self.pool.add_double(*v).ok()?;
                            self.code.push(Instruction::Ldc2_w(idx));
                        }
                        Some(())
                    }
                    (BasicKind::Object, Value::Object(None)) => {
                        self.code.push(Instruction::Aconst_null);
                        Some(())
                    }
                    (BasicKind::Object, Value::Object(Some(obj))) => {
                        let cp_idx = self.add_const_object(obj)?;
                        self.emit_ldc(cp_idx);
                        Some(())
                    }
                    _ => None,
                }
            }
            MhVal::SelectAlternative {
                test_local,
                if_true,
                if_false,
            } => {
                if expected != BasicKind::Object {
                    return None;
                }
                let else_lbl = self.new_label();
                let end_lbl = self.new_label();
                self.emit_load_local(*test_local, BasicKind::Int);
                self.emit_branch(BranchKind::Ifeq, else_lbl);
                self.push_val(
                    &MhVal::Const {
                        value: if_true.clone(),
                        kind: BasicKind::Object,
                    },
                    BasicKind::Object,
                )?;
                self.emit_branch(BranchKind::Goto, end_lbl);
                self.bind_label(else_lbl);
                self.push_val(
                    &MhVal::Const {
                        value: if_false.clone(),
                        kind: BasicKind::Object,
                    },
                    BasicKind::Object,
                )?;
                self.bind_label(end_lbl);
                Some(())
            }
        }
    }

    fn materialize_to_local(&mut self, val: &MhVal, expected: BasicKind) -> Option<u16> {
        if let MhVal::Local { slot, kind } = val
            && *kind == expected
        {
            return Some(*slot);
        }
        self.push_val(val, expected)?;
        let slot = self.alloc_local(expected)?;
        self.emit_store_local(slot, expected);
        Some(slot)
    }

    fn store_stack_result(&mut self, kind: BasicKind) -> Option<MhVal> {
        if kind == BasicKind::Void {
            return Some(MhVal::Void);
        }
        let slot = self.alloc_local(kind)?;
        self.emit_store_local(slot, kind);
        Some(MhVal::Local { slot, kind })
    }

    async fn emit_require_non_null(&mut self) -> Option<()> {
        let objects_cls = self.thread.class("java/util/Objects").await.ok()?;
        let req_method = objects_cls
            .resolve_method("requireNonNull", "(Ljava/lang/Object;)Ljava/lang/Object;")
            .ok()?;
        let cp_idx = self.add_method_cp(
            &req_method.declaring_class,
            &req_method.declaring_class,
            &req_method.method,
            false,
        )?;
        self.code.push(Instruction::Invokestatic(cp_idx));
        self.has_side_effect = true;
        Some(())
    }

    fn lower_mh<'b>(
        &'b mut self,
        mh: Value,
        args: &'b [MhVal],
        expected_ret: BasicKind,
        depth: usize,
        in_branch: bool,
    ) -> BoxFuture<'b, crate::Result<Option<MhVal>>> {
        Box::pin(async move {
            if depth > MAX_LOWER_DEPTH || self.code.len() > MAX_LOWER_INSNS {
                return Ok(None);
            }
            let Ok(mh_class) = mh.as_object_ref().map(|o| o.class().name().to_owned()) else {
                return Ok(None);
            };

            // 1. Immutable DelegatingMethodHandle wrappers (`CountingWrapper`, `AsVarargsCollector`,
            //    `WrappedMember`, `IntrinsicMethodHandle`).
            match mh_class.as_str() {
                "java/lang/invoke/MethodHandleImpl$IntrinsicMethodHandle" => {
                    if let Some(res) = self
                        .try_lower_intrinsic_mh(&mh, args, expected_ret, depth, in_branch)
                        .await?
                    {
                        return Ok(Some(res));
                    }
                    let target = mh.as_object_ref().ok().and_then(|o| o.value("target").ok());
                    if let Some(t) = target.filter(|v| !v.is_null()) {
                        return self
                            .lower_mh(t, args, expected_ret, depth + 1, in_branch)
                            .await;
                    }
                    return Ok(None);
                }
                "java/lang/invoke/MethodHandleImpl$CountingWrapper"
                | "java/lang/invoke/MethodHandleImpl$AsVarargsCollector"
                | "java/lang/invoke/MethodHandleImpl$WrappedMember" => {
                    let target = mh.as_object_ref().ok().and_then(|o| o.value("target").ok());
                    if let Some(t) = target.filter(|v| !v.is_null()) {
                        return self
                            .lower_mh(t, args, expected_ret, depth + 1, in_branch)
                            .await;
                    }
                    return Ok(None);
                }
                _ => {}
            }

            // 2. DirectMethodHandle and its specialized subclasses.
            if mh_class == "java/lang/invoke/DirectMethodHandle"
                || mh_class.starts_with("java/lang/invoke/DirectMethodHandle$")
            {
                return self
                    .lower_direct_mh(&mh, &mh_class, args, expected_ret, in_branch)
                    .await;
            }

            // 3. BoundMethodHandle / SimpleMethodHandle / general LambdaForm carrier.
            // Recognize JDK 21+ `MethodHandles.tableSwitch` BMH (`Species_LLLL` with
            // `argL0 = defaultCase`, `argL3 = MethodHandleImpl$CasesHolder`) and lower directly to
            // an inline `int` switch with zero `Object[]` boxing or `invokeWithArguments`.
            if mh_class == "java/lang/invoke/BoundMethodHandle$Species_LLLL"
                && let Some(res) = self
                    .try_lower_bmh_table_switch(&mh, args, expected_ret, depth, in_branch)
                    .await?
            {
                return Ok(Some(res));
            }
            let form_opt = mh
                .as_object_ref()
                .ok()
                .and_then(|o| o.value("form").ok())
                .filter(|v| !v.is_null());
            let Some(form) = form_opt else {
                return Ok(None);
            };
            self.lower_lambda_form(mh, form, args, expected_ret, depth, in_branch)
                .await
        })
    }

    async fn try_lower_bmh_table_switch(
        &mut self,
        mh: &Value,
        args: &[MhVal],
        expected_ret: BasicKind,
        depth: usize,
        in_branch: bool,
    ) -> crate::Result<Option<MhVal>> {
        let (cases_holder, default_case, default_cls) = {
            let Ok(obj) = mh.as_object_ref() else {
                return Ok(None);
            };
            let Ok(cases_arg) = obj.value("argL3") else {
                return Ok(None);
            };
            if cases_arg.is_null()
                || !cases_arg.as_object_ref().is_ok_and(|o| {
                    o.class().name() == "java/lang/invoke/MethodHandleImpl$CasesHolder"
                })
            {
                return Ok(None);
            }
            let Ok(default_arg) = obj.value("argL0") else {
                return Ok(None);
            };
            if default_arg.is_null() {
                return Ok(None);
            }
            let default_cls = {
                let Ok(a0_obj) = default_arg.as_object_ref() else {
                    return Ok(None);
                };
                a0_obj.class().clone()
            };
            let form_is_table_switch = obj
                .value("form")
                .ok()
                .filter(|v| !v.is_null())
                .and_then(|f| {
                    let f_ref = f.as_object_ref().ok()?;
                    let debug_match = f_ref
                        .value("debugName")
                        .ok()
                        .and_then(|v| v.as_string().ok())
                        .is_some_and(|s| s == "tableSwitch");
                    let kind_match = f_ref
                        .value("kind")
                        .ok()
                        .filter(|v| !v.is_null())
                        .and_then(|k| k.as_object_ref().ok()?.value("name").ok()?.as_string().ok())
                        .is_some_and(|s| s == "TABLE_SWITCH");
                    Some(debug_match || kind_match)
                })
                .unwrap_or(false);
            if !form_is_table_switch {
                return Ok(None);
            }
            (cases_arg, default_arg, default_cls)
        };
        let mh_base = self.thread.class("java/lang/invoke/MethodHandle").await?;
        if !mh_base
            .is_assignable_from(&**self.thread, &default_cls)
            .await?
        {
            return Ok(None);
        }
        self.lower_table_switch(
            cases_holder,
            default_case,
            args,
            expected_ret,
            depth,
            in_branch,
        )
        .await
    }

    async fn try_lower_intrinsic_mh(
        &mut self,
        mh: &Value,
        args: &[MhVal],
        expected_ret: BasicKind,
        depth: usize,
        in_branch: bool,
    ) -> crate::Result<Option<MhVal>> {
        let (intr_name, intr_data, target_opt) = {
            let Ok(obj) = mh.as_object_ref() else {
                return Ok(None);
            };
            let intr_name = obj
                .value("intrinsicName")
                .ok()
                .filter(|v| !v.is_null())
                .and_then(|v| v.as_object_ref().ok()?.value("name").ok()?.as_string().ok());
            let intr_data = obj.value("intrinsicData").ok().filter(|v| !v.is_null());
            let target = obj.value("target").ok().filter(|v| !v.is_null());
            (intr_name, intr_data, target)
        };
        if intr_name.as_deref() != Some("TABLE_SWITCH") {
            return Ok(None);
        }
        let (Some(cases_holder), Some(target_bmh)) = (intr_data, target_opt) else {
            return Ok(None);
        };
        let (default_case, a0_class) = {
            let Ok(bmh_obj) = target_bmh.as_object_ref() else {
                return Ok(None);
            };
            let Ok(default_arg) = bmh_obj.value("argL0") else {
                return Ok(None);
            };
            if default_arg.is_null() {
                return Ok(None);
            }
            let Ok(a0_obj) = default_arg.as_object_ref() else {
                return Ok(None);
            };
            let cls = a0_obj.class().clone();
            (default_arg, cls)
        };
        let mh_base = self.thread.class("java/lang/invoke/MethodHandle").await?;
        if !mh_base
            .is_assignable_from(&**self.thread, &a0_class)
            .await?
        {
            return Ok(None);
        }
        self.lower_table_switch(
            cases_holder,
            default_case,
            args,
            expected_ret,
            depth,
            in_branch,
        )
        .await
    }

    async fn lower_table_switch(
        &mut self,
        cases_holder: Value,
        default_case: Value,
        args: &[MhVal],
        expected_ret: BasicKind,
        depth: usize,
        in_branch: bool,
    ) -> crate::Result<Option<MhVal>> {
        let Some(first_arg) = args.first() else {
            return Ok(None);
        };
        if first_arg.kind() != BasicKind::Int {
            return Ok(None);
        }
        let cases = {
            let Ok(holder_obj) = cases_holder.as_object_ref() else {
                return Ok(None);
            };
            let Ok(arr) = holder_obj.value("cases") else {
                return Ok(None);
            };
            let Ok(arr_ref) = arr.as_reference() else {
                return Ok(None);
            };
            let Ok((_, elems)) = arr_ref.as_class_vec_ref() else {
                return Ok(None);
            };
            elems
        };
        if cases.len() > MAX_TABLE_SWITCH_CASES {
            return Ok(None);
        }

        // Constant-fold immediately if the switch selector is compile-time constant.
        if let MhVal::Const {
            value: Value::Int(sel),
            ..
        } = first_arg
        {
            let chosen = usize::try_from(*sel)
                .ok()
                .and_then(|i| cases.get(i))
                .cloned()
                .unwrap_or(default_case);
            return self
                .lower_mh(chosen, args, expected_ret, depth + 1, in_branch)
                .await;
        }

        let Some(sel_slot) = self.materialize_to_local(first_arg, BasicKind::Int) else {
            return Ok(None);
        };
        let res_slot = if expected_ret == BasicKind::Void {
            None
        } else {
            let Some(s) = self.alloc_local(expected_ret) else {
                return Ok(None);
            };
            Some(s)
        };
        let default_lbl = self.new_label();
        let end_lbl = self.new_label();
        self.emit_load_local(sel_slot, BasicKind::Int);
        self.emit_branch(BranchKind::Iflt, default_lbl);

        for (case_idx, case_mh) in cases.into_iter().enumerate() {
            let next_lbl = self.new_label();
            let Ok(case_i32) = i32::try_from(case_idx) else {
                return Ok(None);
            };
            self.emit_load_local(sel_slot, BasicKind::Int);
            if self.emit_int_const(case_i32).is_none() {
                return Ok(None);
            }
            self.emit_branch(BranchKind::IfIcmpne, next_lbl);
            let Some(val) = self
                .lower_mh(case_mh, args, expected_ret, depth + 1, true)
                .await?
            else {
                return Ok(None);
            };
            if let Some(rs) = res_slot {
                if self.push_val(&val, expected_ret).is_none() {
                    return Ok(None);
                }
                self.emit_store_local(rs, expected_ret);
            }
            self.emit_branch(BranchKind::Goto, end_lbl);
            self.bind_label(next_lbl);
        }

        self.bind_label(default_lbl);
        let Some(def_val) = self
            .lower_mh(default_case, args, expected_ret, depth + 1, true)
            .await?
        else {
            return Ok(None);
        };
        if let Some(rs) = res_slot {
            if self.push_val(&def_val, expected_ret).is_none() {
                return Ok(None);
            }
            self.emit_store_local(rs, expected_ret);
        }
        self.bind_label(end_lbl);
        self.has_side_effect = true;
        Ok(Some(match res_slot {
            Some(slot) => MhVal::Local {
                slot,
                kind: expected_ret,
            },
            None => MhVal::Void,
        }))
    }

    async fn lower_direct_mh(
        &mut self,
        mh: &Value,
        mh_class: &str,
        args: &[MhVal],
        expected_ret: BasicKind,
        in_branch: bool,
    ) -> crate::Result<Option<MhVal>> {
        // DirectMethodHandle$Constructor
        if mh_class == "java/lang/invoke/DirectMethodHandle$Constructor" {
            let (instance_class_val, init_member) = {
                let Ok(obj) = mh.as_object_ref() else {
                    return Ok(None);
                };
                let Ok(ic) = obj.value("instanceClass") else {
                    return Ok(None);
                };
                let Ok(im) = obj.value("initMethod") else {
                    return Ok(None);
                };
                if ic.is_null() || im.is_null() {
                    return Ok(None);
                }
                (ic, im)
            };
            let Ok(target_class) = ristretto_intrinsics::java::lang::class::get_class_no_init(
                &**self.thread,
                &instance_class_val,
            )
            .await
            else {
                return Ok(None);
            };
            if is_holder_class(target_class.name()) || check_new_target(&target_class).is_err() {
                return Ok(None);
            }
            if matches!(
                target_class.initialization_state()?,
                InitializationState::BeingInitialized { .. } | InitializationState::Failed { .. }
            ) {
                return Ok(None);
            }
            let Some((init_class, init_name, init_desc, _)) =
                extract_member_info(self.thread, &init_member).await
            else {
                return Ok(None);
            };
            if init_name != "<init>" || !Arc::ptr_eq(&init_class, &target_class) {
                return Ok(None);
            }
            let Ok(resolved) = target_class.resolve_method("<init>", &init_desc) else {
                return Ok(None);
            };
            if resolved.method.is_static() || !Arc::ptr_eq(&resolved.declaring_class, &target_class)
            {
                return Ok(None);
            }
            let desc_java = JavaStr::cow_from_str(&init_desc);
            let Ok((m_params, m_ret)) = FieldType::parse_method_descriptor(&desc_java) else {
                return Ok(None);
            };
            if m_ret.is_some() || m_params.len() != args.len() || expected_ret != BasicKind::Object
            {
                return Ok(None);
            }
            let Some(cls_cp) = self.add_class_cp(&target_class) else {
                return Ok(None);
            };
            let Some(ctor_cp) = self.add_method_cp(
                &resolved.declaring_class,
                &resolved.declaring_class,
                &resolved.method,
                false,
            ) else {
                return Ok(None);
            };
            self.code.push(Instruction::New(cls_cp));
            self.code.push(Instruction::Dup);
            for (arg, ft) in args.iter().zip(m_params.iter()) {
                if self.push_val(arg, BasicKind::from_field_type(ft)).is_none() {
                    return Ok(None);
                }
            }
            self.code.push(Instruction::Invokespecial(ctor_cp));
            self.has_side_effect = true;
            return Ok(self.store_stack_result(BasicKind::Object));
        }

        // DirectMethodHandle$Accessor / $StaticAccessor / base / $Special / $Interface / $EnsureInitialized
        let (member_val, check_class_val) = {
            let Ok(obj) = mh.as_object_ref() else {
                return Ok(None);
            };
            let Ok(member) = obj.value("member") else {
                return Ok(None);
            };
            if member.is_null() {
                return Ok(None);
            }
            let check_cls = match mh_class {
                "java/lang/invoke/DirectMethodHandle$Interface" => obj.value("refc").ok(),
                "java/lang/invoke/DirectMethodHandle$Special" => obj.value("caller").ok(),
                "java/lang/invoke/DirectMethodHandle$Accessor"
                | "java/lang/invoke/DirectMethodHandle$StaticAccessor" => {
                    obj.value("fieldType").ok()
                }
                _ => None,
            }
            .filter(|v| !v.is_null());
            (member, check_cls)
        };

        let dmh_for_recv_check = matches!(
            mh_class,
            "java/lang/invoke/DirectMethodHandle$Interface"
                | "java/lang/invoke/DirectMethodHandle$Special"
        )
        .then_some(mh);

        self.lower_member_call(
            &member_val,
            None,
            check_class_val.as_ref(),
            dmh_for_recv_check,
            args,
            expected_ret,
            in_branch,
        )
        .await
    }

    fn emit_dmh_check_receiver(&mut self, dmh: &Value, recv: &MhVal) -> Option<()> {
        let Value::Object(Some(dmh_gc)) = dmh else {
            return None;
        };
        let dmh_cls = dmh_gc.object_class().ok()?;
        let resolved = dmh_cls
            .resolve_method("checkReceiver", "(Ljava/lang/Object;)Ljava/lang/Object;")
            .ok()?;
        if resolved.method.is_static() {
            return None;
        }
        let dmh_cp = self.add_const_object(dmh_gc)?;
        let cp_idx =
            self.add_method_cp(&dmh_cls, &resolved.declaring_class, &resolved.method, false)?;
        self.emit_ldc(dmh_cp);
        self.push_val(recv, BasicKind::Object)?;
        self.code.push(Instruction::Invokevirtual(cp_idx));
        self.has_side_effect = true;
        Some(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "member lowering threads optional ref-kind override, type/receiver check metadata, and branch context"
    )]
    async fn lower_member_call(
        &mut self,
        member_val: &Value,
        override_ref_kind: Option<ReferenceKind>,
        check_class_val: Option<&Value>,
        dmh_for_recv_check: Option<&Value>,
        args: &[MhVal],
        expected_ret: BasicKind,
        _in_branch: bool,
    ) -> crate::Result<Option<MhVal>> {
        let Some((target_class, member_name, member_desc, raw_ref_kind)) =
            extract_member_info(self.thread, member_val).await
        else {
            return Ok(None);
        };
        if is_holder_class(target_class.name()) {
            return Ok(None);
        }
        let member_ref_kind = override_ref_kind.unwrap_or(raw_ref_kind);

        match member_ref_kind {
            ReferenceKind::GetField | ReferenceKind::PutField => {
                let Ok(ft) = FieldType::parse(&member_desc) else {
                    return Ok(None);
                };
                let Ok(Some((declaring_class, field))) =
                    target_class.resolve_field(&member_name, Some(&ft))
                else {
                    return Ok(None);
                };
                if field
                    .access_flags()
                    .contains(ristretto_classfile::FieldAccessFlags::STATIC)
                {
                    return Ok(None);
                }
                let f_kind = BasicKind::from_field_type(field.field_type());
                let Some(field_cp) = self.add_field_cp(&declaring_class, &field) else {
                    return Ok(None);
                };
                if member_ref_kind == ReferenceKind::GetField {
                    if args.len() != 1 || expected_ret != f_kind {
                        return Ok(None);
                    }
                    let Some(recv) = args.first() else {
                        return Ok(None);
                    };
                    if self.push_val(recv, BasicKind::Object).is_none() {
                        return Ok(None);
                    }
                    self.code.push(Instruction::Getfield(field_cp));
                    self.has_side_effect = true;
                    return Ok(self.store_stack_result(f_kind));
                }
                // PutField
                if args.len() != 2 || expected_ret != BasicKind::Void {
                    return Ok(None);
                }
                let (Some(recv), Some(val)) = (args.first(), args.get(1)) else {
                    return Ok(None);
                };
                if self.push_val(recv, BasicKind::Object).is_none() {
                    return Ok(None);
                }
                let need_val_cast = matches!(
                    field.field_type(),
                    FieldType::Object(_) | FieldType::Array(_)
                );
                if need_val_cast {
                    // Preserve DirectMethodHandle$Accessor ordering: null-check receiver before value checkcast.
                    if self.emit_require_non_null().await.is_none() {
                        return Ok(None);
                    }
                }
                if self.push_val(val, f_kind).is_none() {
                    return Ok(None);
                }
                if need_val_cast && let Some(check_mirror) = check_class_val {
                    let Ok(check_cls) = ristretto_intrinsics::java::lang::class::get_class_no_init(
                        &**self.thread,
                        check_mirror,
                    )
                    .await
                    else {
                        return Ok(None);
                    };
                    if !check_cls.is_primitive() && check_cls.name() != "java/lang/Object" {
                        let Some(cast_cp) = self.add_class_cp(&check_cls) else {
                            return Ok(None);
                        };
                        self.code.push(Instruction::Checkcast(cast_cp));
                    }
                }
                self.code.push(Instruction::Putfield(field_cp));
                self.has_side_effect = true;
                Ok(Some(MhVal::Void))
            }
            ReferenceKind::GetStatic | ReferenceKind::PutStatic => {
                let Ok(ft) = FieldType::parse(&member_desc) else {
                    return Ok(None);
                };
                let Ok(Some((declaring_class, field))) =
                    target_class.resolve_field(&member_name, Some(&ft))
                else {
                    return Ok(None);
                };
                if !field
                    .access_flags()
                    .contains(ristretto_classfile::FieldAccessFlags::STATIC)
                {
                    return Ok(None);
                }
                let f_kind = BasicKind::from_field_type(field.field_type());
                let Some(field_cp) = self.add_field_cp(&declaring_class, &field) else {
                    return Ok(None);
                };
                if member_ref_kind == ReferenceKind::GetStatic {
                    if !args.is_empty() || expected_ret != f_kind {
                        return Ok(None);
                    }
                    self.code.push(Instruction::Getstatic(field_cp));
                    self.has_side_effect = true;
                    return Ok(self.store_stack_result(f_kind));
                }
                if args.len() != 1 || expected_ret != BasicKind::Void {
                    return Ok(None);
                }
                let Some(val) = args.first() else {
                    return Ok(None);
                };
                if self.push_val(val, f_kind).is_none() {
                    return Ok(None);
                }
                if matches!(
                    field.field_type(),
                    FieldType::Object(_) | FieldType::Array(_)
                ) && let Some(check_mirror) = check_class_val
                {
                    let Ok(check_cls) = ristretto_intrinsics::java::lang::class::get_class_no_init(
                        &**self.thread,
                        check_mirror,
                    )
                    .await
                    else {
                        return Ok(None);
                    };
                    if !check_cls.is_primitive() && check_cls.name() != "java/lang/Object" {
                        let Some(cast_cp) = self.add_class_cp(&check_cls) else {
                            return Ok(None);
                        };
                        self.code.push(Instruction::Checkcast(cast_cp));
                    }
                }
                self.code.push(Instruction::Putstatic(field_cp));
                self.has_side_effect = true;
                Ok(Some(MhVal::Void))
            }
            ReferenceKind::InvokeStatic => {
                let desc_java = JavaStr::cow_from_str(&member_desc);
                let Ok((m_params, m_ret)) = FieldType::parse_method_descriptor(&desc_java) else {
                    return Ok(None);
                };
                let ret_kind = BasicKind::from_opt_field_type(m_ret.as_ref());
                if m_params.len() != args.len() || expected_ret != ret_kind {
                    return Ok(None);
                }
                let Ok(resolved) = target_class.resolve_method(&member_name, &member_desc) else {
                    return Ok(None);
                };
                if !resolved.method.is_static() {
                    return Ok(None);
                }
                if matches!(
                    resolved.declaring_class.initialization_state()?,
                    InitializationState::BeingInitialized { .. }
                        | InitializationState::Failed { .. }
                ) {
                    return Ok(None);
                }
                let is_iface = resolved.declaring_class.is_interface();
                let Some(cp_idx) = self.add_method_cp(
                    &resolved.declaring_class,
                    &resolved.declaring_class,
                    &resolved.method,
                    is_iface,
                ) else {
                    return Ok(None);
                };
                for (arg, ft) in args.iter().zip(m_params.iter()) {
                    if self.push_val(arg, BasicKind::from_field_type(ft)).is_none() {
                        return Ok(None);
                    }
                }
                self.code.push(Instruction::Invokestatic(cp_idx));
                self.has_side_effect = true;
                Ok(self.store_stack_result(ret_kind))
            }
            ReferenceKind::InvokeSpecial => {
                if member_name == "<init>" {
                    return Ok(None);
                }
                let desc_java = JavaStr::cow_from_str(&member_desc);
                let Ok((m_params, m_ret)) = FieldType::parse_method_descriptor(&desc_java) else {
                    return Ok(None);
                };
                let ret_kind = BasicKind::from_opt_field_type(m_ret.as_ref());
                if m_params.len() + 1 != args.len() || expected_ret != ret_kind {
                    return Ok(None);
                }
                let Ok(resolved) = target_class.resolve_method(&member_name, &member_desc) else {
                    return Ok(None);
                };
                let Ok(selected) = target_class.select_special_method(&target_class, &resolved)
                else {
                    return Ok(None);
                };
                if selected.method.is_static() {
                    return Ok(None);
                }
                let is_iface = selected.declaring_class.is_interface();
                let Some(cp_idx) = self.add_method_cp(
                    &selected.declaring_class,
                    &selected.declaring_class,
                    &selected.method,
                    is_iface,
                ) else {
                    return Ok(None);
                };
                let Some(recv) = args.first() else {
                    return Ok(None);
                };
                let mut checked_special_recv = false;
                if let Some(caller_mirror) = check_class_val {
                    let Ok(caller_cls) =
                        ristretto_intrinsics::java::lang::class::get_class_no_init(
                            &**self.thread,
                            caller_mirror,
                        )
                        .await
                    else {
                        return Ok(None);
                    };
                    if caller_cls.is_interface() || !Arc::ptr_eq(&caller_cls, &target_class) {
                        let Some(dmh) = dmh_for_recv_check else {
                            return Ok(None);
                        };
                        if self.emit_dmh_check_receiver(dmh, recv).is_none() {
                            return Ok(None);
                        }
                        checked_special_recv = true;
                    }
                }
                if !checked_special_recv && self.push_val(recv, BasicKind::Object).is_none() {
                    return Ok(None);
                }
                for (arg, ft) in args.iter().skip(1).zip(m_params.iter()) {
                    if self.push_val(arg, BasicKind::from_field_type(ft)).is_none() {
                        return Ok(None);
                    }
                }
                self.code.push(Instruction::Invokespecial(cp_idx));
                self.has_side_effect = true;
                Ok(self.store_stack_result(ret_kind))
            }
            ReferenceKind::InvokeVirtual => {
                let desc_java = JavaStr::cow_from_str(&member_desc);
                let Ok((m_params, m_ret)) = FieldType::parse_method_descriptor(&desc_java) else {
                    return Ok(None);
                };
                let ret_kind = BasicKind::from_opt_field_type(m_ret.as_ref());
                if m_params.len() + 1 != args.len() || expected_ret != ret_kind {
                    return Ok(None);
                }
                // Special intrinsic optimization: `Class.isInstance(Object)` and `Class.cast(Object)`
                // on a compile-time constant `Class` lower directly to `Instanceof` / `Checkcast`!
                if dmh_for_recv_check.is_none()
                    && target_class.name() == "java/lang/Class"
                    && let (Some(MhVal::Const { value: cls_val, .. }), Some(obj_arg)) =
                        (args.first(), args.get(1))
                    && !cls_val.is_null()
                {
                    if member_name == "isInstance" && member_desc == "(Ljava/lang/Object;)Z" {
                        return self.lower_const_class_is_instance(cls_val, obj_arg).await;
                    }
                    if member_name == "cast"
                        && member_desc == "(Ljava/lang/Object;)Ljava/lang/Object;"
                    {
                        return self.lower_const_class_cast(cls_val, obj_arg).await;
                    }
                }
                let Ok(resolved) = target_class.resolve_method(&member_name, &member_desc) else {
                    return Ok(None);
                };
                if resolved.method.is_static() {
                    return Ok(None);
                }
                // Record referenced target_class alongside declaring_class so virtual dispatch
                // uses the exact receiver type for CHA/devirtualization while inlining uses the
                // declaring class's ClassFile/constant pool.
                let Some(cp_idx) = self.add_method_cp(
                    &target_class,
                    &resolved.declaring_class,
                    &resolved.method,
                    false,
                ) else {
                    return Ok(None);
                };
                let Some(recv) = args.first() else {
                    return Ok(None);
                };
                if let Some(dmh) = dmh_for_recv_check {
                    if self.emit_dmh_check_receiver(dmh, recv).is_none() {
                        return Ok(None);
                    }
                } else if self.push_val(recv, BasicKind::Object).is_none() {
                    return Ok(None);
                }
                for (arg, ft) in args.iter().skip(1).zip(m_params.iter()) {
                    if self.push_val(arg, BasicKind::from_field_type(ft)).is_none() {
                        return Ok(None);
                    }
                }
                self.code.push(Instruction::Invokevirtual(cp_idx));
                self.has_side_effect = true;
                Ok(self.store_stack_result(ret_kind))
            }
            ReferenceKind::InvokeInterface => {
                let desc_java = JavaStr::cow_from_str(&member_desc);
                let Ok((m_params, m_ret)) = FieldType::parse_method_descriptor(&desc_java) else {
                    return Ok(None);
                };
                let ret_kind = BasicKind::from_opt_field_type(m_ret.as_ref());
                if m_params.len() + 1 != args.len() || expected_ret != ret_kind {
                    return Ok(None);
                }
                let Ok(resolved) = target_class
                    .resolve_interface_method(&member_name, &member_desc)
                    .or_else(|_| target_class.resolve_method(&member_name, &member_desc))
                else {
                    return Ok(None);
                };
                if resolved.method.is_static() {
                    return Ok(None);
                }
                let Some(cp_idx) = self.add_method_cp(
                    &target_class,
                    &resolved.declaring_class,
                    &resolved.method,
                    true,
                ) else {
                    return Ok(None);
                };
                let mut count: u16 = 1;
                for ft in &m_params {
                    count = count.saturating_add(BasicKind::from_field_type(ft).local_slots());
                }
                let Ok(count_u8) = u8::try_from(count) else {
                    return Ok(None);
                };
                let Some(recv) = args.first() else {
                    return Ok(None);
                };
                if let Some(refc_mirror) = check_class_val {
                    let Ok(refc_cls) = ristretto_intrinsics::java::lang::class::get_class_no_init(
                        &**self.thread,
                        refc_mirror,
                    )
                    .await
                    else {
                        return Ok(None);
                    };
                    if !self.track_class(&refc_cls) {
                        return Ok(None);
                    }
                }
                // Always emit `DirectMethodHandle$Interface.checkReceiver` even when
                // `refc == target_class`: Fast-JIT CHA devirtualization (`inliner.rs` /
                // `invoke.rs`) may devirtualize the emitted `Invokeinterface` to a unique
                // concrete implementor without re-verifying interface implementation, and JVM
                // bytecode verification treats interface types as `java/lang/Object`
                // (JVMS §4.10.1.2). `checkReceiver` enforces `NullPointerException` on null and
                // `IncompatibleClassChangeError` on non-implementing receivers before dispatch.
                if let Some(dmh) = dmh_for_recv_check {
                    if self.emit_dmh_check_receiver(dmh, recv).is_none() {
                        return Ok(None);
                    }
                } else if self.push_val(recv, BasicKind::Object).is_none() {
                    return Ok(None);
                }
                for (arg, ft) in args.iter().skip(1).zip(m_params.iter()) {
                    if self.push_val(arg, BasicKind::from_field_type(ft)).is_none() {
                        return Ok(None);
                    }
                }
                self.code
                    .push(Instruction::Invokeinterface(cp_idx, count_u8));
                self.has_side_effect = true;
                Ok(self.store_stack_result(ret_kind))
            }
            ReferenceKind::NewInvokeSpecial => Ok(None),
        }
    }

    async fn lower_const_class_is_instance(
        &mut self,
        cls_val: &Value,
        obj_arg: &MhVal,
    ) -> crate::Result<Option<MhVal>> {
        let Ok(target_cls) =
            ristretto_intrinsics::java::lang::class::get_class_no_init(&**self.thread, cls_val)
                .await
        else {
            return Ok(None);
        };
        if target_cls.is_primitive() {
            return Ok(Some(MhVal::Const {
                value: Value::Int(0),
                kind: BasicKind::Int,
            }));
        }
        if let MhVal::Const {
            value: Value::Object(None),
            ..
        } = obj_arg
        {
            return Ok(Some(MhVal::Const {
                value: Value::Int(0),
                kind: BasicKind::Int,
            }));
        }
        let Some(cls_cp) = self.add_class_cp(&target_cls) else {
            return Ok(None);
        };
        if self.push_val(obj_arg, BasicKind::Object).is_none() {
            return Ok(None);
        }
        self.code.push(Instruction::Instanceof(cls_cp));
        self.has_side_effect = true;
        Ok(self.store_stack_result(BasicKind::Int))
    }

    async fn lower_const_class_cast(
        &mut self,
        cls_val: &Value,
        obj_arg: &MhVal,
    ) -> crate::Result<Option<MhVal>> {
        let Ok(target_cls) =
            ristretto_intrinsics::java::lang::class::get_class_no_init(&**self.thread, cls_val)
                .await
        else {
            return Ok(None);
        };
        if target_cls.is_primitive() {
            return Ok(None);
        }
        if target_cls.name() == "java/lang/Object" {
            return Ok(Some(obj_arg.clone()));
        }
        if let MhVal::Const {
            value: Value::Object(None),
            ..
        } = obj_arg
        {
            return Ok(Some(obj_arg.clone()));
        }
        let Some(cls_cp) = self.add_class_cp(&target_cls) else {
            return Ok(None);
        };
        if self.push_val(obj_arg, BasicKind::Object).is_none() {
            return Ok(None);
        }
        self.code.push(Instruction::Checkcast(cls_cp));
        self.has_side_effect = true;
        Ok(self.store_stack_result(BasicKind::Object))
    }

    async fn lower_lambda_form(
        &mut self,
        mh: Value,
        form: Value,
        args: &[MhVal],
        expected_ret: BasicKind,
        depth: usize,
        in_branch: bool,
    ) -> crate::Result<Option<MhVal>> {
        let (arity, result_index, names) = {
            let Ok(form_ref) = form.as_object_ref() else {
                return Ok(None);
            };
            let Ok(arity_i32) = form_ref.value("arity").and_then(|v| v.as_i32()) else {
                return Ok(None);
            };
            let Ok(arity) = usize::try_from(arity_i32) else {
                return Ok(None);
            };
            let Ok(result_index) = form_ref.value("result").and_then(|v| v.as_i32()) else {
                return Ok(None);
            };
            let Ok(names_val) = form_ref.value("names") else {
                return Ok(None);
            };
            let Ok(names_ref) = names_val.as_reference() else {
                return Ok(None);
            };
            let Ok((_, elems)) = names_ref.as_class_vec_ref() else {
                return Ok(None);
            };
            (arity, result_index, elems)
        };

        if args.len() + 1 != arity {
            return Ok(None);
        }

        let mut env: Vec<MhVal> = Vec::with_capacity(names.len());
        env.push(MhVal::Const {
            value: mh,
            kind: BasicKind::Object,
        });
        env.extend_from_slice(args);

        for name in names.iter().skip(arity) {
            if name.is_null() {
                env.push(MhVal::Void);
                continue;
            }
            if self.code.len() > MAX_LOWER_INSNS {
                return Ok(None);
            }
            let Some(val) = self.lower_name(name, &env, depth, in_branch).await? else {
                return Ok(None);
            };
            env.push(val);
        }

        if result_index < 0 {
            if expected_ret != BasicKind::Void {
                return Ok(None);
            }
            Ok(Some(MhVal::Void))
        } else {
            let Ok(res_idx) = usize::try_from(result_index) else {
                return Ok(None);
            };
            let Some(res) = env.get(res_idx) else {
                return Ok(None);
            };
            if res.kind() != expected_ret {
                return Ok(None);
            }
            Ok(Some(res.clone()))
        }
    }

    async fn lower_name(
        &mut self,
        name: &Value,
        env: &[MhVal],
        depth: usize,
        in_branch: bool,
    ) -> crate::Result<Option<MhVal>> {
        let (args_elems, function, name_kind) = {
            let Ok(name_ref) = name.as_object_ref() else {
                return Ok(None);
            };
            let Ok(args_val) = name_ref.value("arguments") else {
                return Ok(None);
            };
            let Ok(args_ref) = args_val.as_reference() else {
                return Ok(None);
            };
            let Ok((_, elems)) = args_ref.as_class_vec_ref() else {
                return Ok(None);
            };
            let Ok(func) = name_ref.value("function") else {
                return Ok(None);
            };
            if func.is_null() {
                return Ok(None);
            }
            let name_kind = name_ref
                .value("type")
                .ok()
                .and_then(|t| BasicKind::from_basic_type_val(&t))
                .unwrap_or(BasicKind::Object);
            (elems, func, name_kind)
        };

        let (intrinsic_name, member, resolved_handle, param_is_prim) = {
            let Ok(func_ref) = function.as_object_ref() else {
                return Ok(None);
            };
            let intr = func_ref
                .value("intrinsicName")
                .ok()
                .filter(|v| !v.is_null())
                .and_then(|v| v.as_object_ref().ok()?.value("name").ok()?.as_string().ok());
            let member = func_ref.value("member").ok().filter(|v| !v.is_null());
            let resolved_handle = func_ref
                .value("resolvedHandle")
                .ok()
                .filter(|v| !v.is_null());
            let param_is_prim = named_function_param_kinds(
                &function,
                member.as_ref(),
                resolved_handle.as_ref(),
                intr.as_deref(),
                name_kind,
            );
            (intr, member, resolved_handle, param_is_prim)
        };

        // Resolve Name.arguments against `env`.
        let mut resolved_args: Vec<MhVal> = Vec::with_capacity(args_elems.len());
        for (idx, arg_val) in args_elems.iter().enumerate() {
            if !arg_val.is_null()
                && arg_val
                    .as_object_ref()
                    .is_ok_and(|o| o.class().name() == "java/lang/invoke/LambdaForm$Name")
            {
                let Some(name_idx) = arg_val
                    .as_object_ref()
                    .ok()
                    .and_then(|o| o.value("index").ok())
                    .and_then(|v| v.as_i32().ok())
                    .and_then(|i| usize::try_from(i).ok())
                else {
                    return Ok(None);
                };
                let Some(val) = env.get(name_idx) else {
                    return Ok(None);
                };
                resolved_args.push(val.clone());
                continue;
            }
            let expected_prim = param_is_prim
                .as_ref()
                .and_then(|v| v.get(idx))
                .copied()
                .unwrap_or(false);
            let Some(const_val) = resolve_const_arg(arg_val, expected_prim) else {
                return Ok(None);
            };
            resolved_args.push(const_val);
        }

        // Handle LambdaForm intrinsics (`IDENTITY`, `ZERO`).
        if let Some(intr) = intrinsic_name.as_deref() {
            match intr {
                "IDENTITY" => {
                    let Some(first) = resolved_args.first() else {
                        return Ok(None);
                    };
                    if first.kind() != name_kind {
                        return Ok(None);
                    }
                    return Ok(Some(first.clone()));
                }
                "ZERO" => {
                    return Ok(Some(MhVal::Const {
                        value: name_kind.zero_value(),
                        kind: name_kind,
                    }));
                }
                _ => {}
            }
        }

        // If `member` is null, fall back to `resolvedHandle` (e.g. NamedFunction(MethodHandle)).
        let Some(member_val) = member else {
            if let Some(handle) = resolved_handle {
                return self
                    .lower_mh(handle, &resolved_args, name_kind, depth + 1, in_branch)
                    .await;
            }
            return Ok(None);
        };

        // Inspect `member` class & name for well-known java.lang.invoke operations.
        let (member_cls_name, member_name, ref_kind) = {
            let Ok(m_ref) = member_val.as_object_ref() else {
                return Ok(None);
            };
            let Ok(clazz_val) = m_ref.value("clazz") else {
                return Ok(None);
            };
            if clazz_val.is_null() {
                return Ok(None);
            }
            let Ok(cls_name) = mirror_internal_name(&clazz_val) else {
                return Ok(None);
            };
            let Ok(mname) = m_ref.value("name").and_then(|v| v.as_string()) else {
                return Ok(None);
            };
            let Ok(flags) = m_ref.value("flags").and_then(|v| v.as_i32()) else {
                return Ok(None);
            };
            let rk_bits = (flags
                & (MemberNameFlags::REFERENCE_KIND_MASK.bits()
                    << MemberNameFlags::REFERENCE_KIND_SHIFT.bits()))
                >> MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
            let Ok(rk_u8) = u8::try_from(rk_bits) else {
                return Ok(None);
            };
            let Ok(rk) = ReferenceKind::try_from(rk_u8) else {
                return Ok(None);
            };
            (cls_name, mname, rk)
        };

        // Case A: BoundMethodHandle$Species_* field getter (`argL0`, `argI0`, `argJ0`, `argF0`, `argD0`, ...)
        if (member_cls_name.starts_with("java/lang/invoke/BoundMethodHandle$Species_")
            || member_cls_name == "java/lang/invoke/BoundMethodHandle")
            && member_name.starts_with("arg")
            && let Some(MhVal::Const { value: bmh_val, .. }) = resolved_args.first()
            && !bmh_val.is_null()
        {
            let Ok(field_val) = bmh_val.as_object_ref().and_then(|o| o.value(&member_name)) else {
                return Ok(None);
            };
            return Ok(Some(MhVal::Const {
                value: field_val,
                kind: name_kind,
            }));
        }

        // Case B: MethodHandle.invokeBasic / linkToStatic / linkToSpecial / linkToVirtual / linkToInterface
        if member_cls_name == "java/lang/invoke/MethodHandle" {
            match member_name.as_str() {
                "invokeBasic" => {
                    let Some(target_arg) = resolved_args.first() else {
                        return Ok(None);
                    };
                    let call_args = resolved_args.get(1..).unwrap_or(&[]);
                    match target_arg {
                        MhVal::Const { value: sub_mh, .. } if !sub_mh.is_null() => {
                            return self
                                .lower_mh(
                                    sub_mh.clone(),
                                    call_args,
                                    name_kind,
                                    depth + 1,
                                    in_branch,
                                )
                                .await;
                        }
                        MhVal::SelectAlternative {
                            test_local,
                            if_true,
                            if_false,
                        } => {
                            let test_slot = *test_local;
                            let true_mh = if_true.clone();
                            let false_mh = if_false.clone();
                            return self
                                .lower_select_alternative_invoke(
                                    test_slot, true_mh, false_mh, call_args, name_kind, depth,
                                )
                                .await;
                        }
                        _ => return Ok(None),
                    }
                }
                "linkToStatic" | "linkToSpecial" | "linkToVirtual" | "linkToInterface" => {
                    let Some(MhVal::Const {
                        value: target_member,
                        ..
                    }) = resolved_args.last()
                    else {
                        return Ok(None);
                    };
                    if target_member.is_null() {
                        return Ok(None);
                    }
                    let override_kind = match member_name.as_str() {
                        "linkToStatic" => ReferenceKind::InvokeStatic,
                        "linkToSpecial" => ReferenceKind::InvokeSpecial,
                        "linkToVirtual" => ReferenceKind::InvokeVirtual,
                        "linkToInterface" => ReferenceKind::InvokeInterface,
                        _ => return Ok(None),
                    };
                    let call_args = resolved_args
                        .get(..resolved_args.len().saturating_sub(1))
                        .unwrap_or(&[]);
                    return self
                        .lower_member_call(
                            target_member,
                            Some(override_kind),
                            None,
                            None,
                            call_args,
                            name_kind,
                            in_branch,
                        )
                        .await;
                }
                _ => return Ok(None),
            }
        }

        // Case C: DirectMethodHandle helper NamedFunctions
        if member_cls_name == "java/lang/invoke/DirectMethodHandle"
            || member_cls_name.starts_with("java/lang/invoke/DirectMethodHandle$")
        {
            match member_name.as_str() {
                "internalMemberName" | "internalMemberNameEnsureInit" => {
                    let Some(MhVal::Const { value: dmh, .. }) = resolved_args.first() else {
                        return Ok(None);
                    };
                    let Ok(dmh_member) = dmh.as_object_ref().and_then(|o| o.value("member")) else {
                        return Ok(None);
                    };
                    if dmh_member.is_null() {
                        return Ok(None);
                    }
                    if member_name == "internalMemberNameEnsureInit" {
                        let Ok(clazz) = dmh_member.as_object_ref().and_then(|o| o.value("clazz"))
                        else {
                            return Ok(None);
                        };
                        let Ok(cls) = ristretto_intrinsics::java::lang::class::get_class_no_init(
                            &**self.thread,
                            &clazz,
                        )
                        .await
                        else {
                            return Ok(None);
                        };
                        // Never trigger `<clinit>` eagerly at compile time; only elide when
                        // the target class is already initialized.
                        if !cls.is_initialized()? {
                            return Ok(None);
                        }
                    }
                    return Ok(Some(MhVal::Const {
                        value: dmh_member,
                        kind: BasicKind::Object,
                    }));
                }
                "ensureInitialized" => {
                    let Some(MhVal::Const { value: dmh, .. }) = resolved_args.first() else {
                        return Ok(None);
                    };
                    let Ok(dmh_member) = dmh.as_object_ref().and_then(|o| o.value("member")) else {
                        return Ok(None);
                    };
                    let Ok(clazz) = dmh_member.as_object_ref().and_then(|o| o.value("clazz"))
                    else {
                        return Ok(None);
                    };
                    let Ok(cls) = ristretto_intrinsics::java::lang::class::get_class_no_init(
                        &**self.thread,
                        &clazz,
                    )
                    .await
                    else {
                        return Ok(None);
                    };
                    // Only elide `ensureInitialized` when already initialized; otherwise bail out
                    // so runtime executes `<clinit>` in exact JVMS order (including inside branches).
                    if !cls.is_initialized()? {
                        return Ok(None);
                    }
                    return Ok(Some(MhVal::Void));
                }
                "checkBase" => {
                    let Some(obj) = resolved_args.first() else {
                        return Ok(None);
                    };
                    if let MhVal::Const {
                        value: Value::Object(Some(_)),
                        ..
                    } = obj
                    {
                        return Ok(Some(obj.clone()));
                    }
                    if self.push_val(obj, BasicKind::Object).is_none() {
                        return Ok(None);
                    }
                    if self.emit_require_non_null().await.is_none() {
                        return Ok(None);
                    }
                    return Ok(self.store_stack_result(BasicKind::Object));
                }
                "checkCast" => {
                    let (Some(MhVal::Const { value: dmh, .. }), Some(obj)) =
                        (resolved_args.first(), resolved_args.get(1))
                    else {
                        return Ok(None);
                    };
                    let Ok(ft_cls) = dmh.as_object_ref().and_then(|o| o.value("fieldType")) else {
                        return Ok(None);
                    };
                    if ft_cls.is_null() {
                        return Ok(Some(obj.clone()));
                    }
                    return self.lower_const_class_cast(&ft_cls, obj).await;
                }
                _ => {}
            }
        }

        // Case D: DelegatingMethodHandle.getTarget
        if member_cls_name == "java/lang/invoke/DelegatingMethodHandle"
            && member_name == "getTarget"
            && let Some(MhVal::Const { value: dmh, .. }) = resolved_args.first()
            && let Ok(target) = dmh.as_object_ref().and_then(|o| o.value("target"))
            && !target.is_null()
        {
            return Ok(Some(MhVal::Const {
                value: target,
                kind: BasicKind::Object,
            }));
        }

        // Case E: MethodHandleImpl / Invokers intrinsic helpers
        if member_cls_name == "java/lang/invoke/MethodHandleImpl" {
            match member_name.as_str() {
                "profileBoolean" => {
                    let Some(val) = resolved_args.first() else {
                        return Ok(None);
                    };
                    return Ok(Some(val.clone()));
                }
                "isCompileConstant" => {
                    let is_const = resolved_args
                        .first()
                        .is_some_and(|v| matches!(v, MhVal::Const { .. }));
                    return Ok(Some(MhVal::Const {
                        value: Value::Int(i32::from(is_const)),
                        kind: BasicKind::Int,
                    }));
                }
                "selectAlternative" => {
                    let (Some(cond), Some(t_arg), Some(f_arg)) = (
                        resolved_args.first(),
                        resolved_args.get(1),
                        resolved_args.get(2),
                    ) else {
                        return Ok(None);
                    };
                    if let MhVal::Const {
                        value: Value::Int(c),
                        ..
                    } = cond
                    {
                        return Ok(Some(if *c != 0 {
                            t_arg.clone()
                        } else {
                            f_arg.clone()
                        }));
                    }
                    if let (MhVal::Const { value: t_mh, .. }, MhVal::Const { value: f_mh, .. }) =
                        (t_arg, f_arg)
                        && !t_mh.is_null()
                        && !f_mh.is_null()
                    {
                        let Some(test_local) = self.materialize_to_local(cond, BasicKind::Int)
                        else {
                            return Ok(None);
                        };
                        return Ok(Some(MhVal::SelectAlternative {
                            test_local,
                            if_true: t_mh.clone(),
                            if_false: f_mh.clone(),
                        }));
                    }
                    return Ok(None);
                }
                "castReference" => {
                    let (Some(MhVal::Const { value: cls_val, .. }), Some(obj_arg)) =
                        (resolved_args.first(), resolved_args.get(1))
                    else {
                        return Ok(None);
                    };
                    if !cls_val.is_null() {
                        return self.lower_const_class_cast(cls_val, obj_arg).await;
                    }
                }
                _ => {}
            }
        }
        if member_cls_name == "java/lang/invoke/MethodHandleImpl$CountingWrapper"
            && member_name == "maybeStopCounting"
            && matches!(
                resolved_args.first(),
                Some(MhVal::Const {
                    value: Value::Object(Some(_)),
                    ..
                })
            )
        {
            return Ok(Some(MhVal::Void));
        }
        if member_cls_name == "java/lang/invoke/Invokers"
            && member_name == "checkCustomized"
            && matches!(
                resolved_args.first(),
                Some(MhVal::Const {
                    value: Value::Object(Some(_)),
                    ..
                })
            )
        {
            return Ok(Some(MhVal::Void));
        }

        // Case F: Holder method invoked directly inside a LambdaForm — only inline when
        // `member_val` is actually `sub_mh.form.vmentry` (excluding `Invokers$Holder` `*_MT` /
        // `linkToCallSite` / `linkToTargetMethod`, where arg 0 is not a vmentry dispatch target).
        if is_holder_class(&member_cls_name) {
            if member_cls_name != "java/lang/invoke/Invokers$Holder"
                && let Some(MhVal::Const { value: sub_mh, .. }) = resolved_args.first()
                && !sub_mh.is_null()
                && sub_mh_vmentry_matches(sub_mh, &member_val, &member_cls_name, &member_name)
            {
                let sub_args = resolved_args.get(1..).unwrap_or(&[]);
                return self
                    .lower_mh(sub_mh.clone(), sub_args, name_kind, depth + 1, in_branch)
                    .await;
            }
            return Ok(None);
        }

        // Case G: General resolved member (method or field).
        let _ = ref_kind;
        self.lower_member_call(
            &member_val,
            None,
            None,
            None,
            &resolved_args,
            name_kind,
            in_branch,
        )
        .await
    }

    async fn lower_select_alternative_invoke(
        &mut self,
        test_slot: u16,
        true_mh: Value,
        false_mh: Value,
        call_args: &[MhVal],
        ret_kind: BasicKind,
        depth: usize,
    ) -> crate::Result<Option<MhVal>> {
        let res_slot = if ret_kind == BasicKind::Void {
            None
        } else {
            let Some(s) = self.alloc_local(ret_kind) else {
                return Ok(None);
            };
            Some(s)
        };
        let else_lbl = self.new_label();
        let end_lbl = self.new_label();

        self.emit_load_local(test_slot, BasicKind::Int);
        self.emit_branch(BranchKind::Ifeq, else_lbl);

        let Some(true_val) = self
            .lower_mh(true_mh, call_args, ret_kind, depth + 1, true)
            .await?
        else {
            return Ok(None);
        };
        if let Some(rs) = res_slot {
            if self.push_val(&true_val, ret_kind).is_none() {
                return Ok(None);
            }
            self.emit_store_local(rs, ret_kind);
        }
        self.emit_branch(BranchKind::Goto, end_lbl);

        self.bind_label(else_lbl);
        let Some(false_val) = self
            .lower_mh(false_mh, call_args, ret_kind, depth + 1, true)
            .await?
        else {
            return Ok(None);
        };
        if let Some(rs) = res_slot {
            if self.push_val(&false_val, ret_kind).is_none() {
                return Ok(None);
            }
            self.emit_store_local(rs, ret_kind);
        }
        self.bind_label(end_lbl);
        self.has_side_effect = true;
        Ok(Some(match res_slot {
            Some(slot) => MhVal::Local {
                slot,
                kind: ret_kind,
            },
            None => MhVal::Void,
        }))
    }

    fn finish(
        mut self,
        caller_class: &Arc<Class>,
        desc_str: &str,
        result_val: &MhVal,
        ret_type: Option<&FieldType>,
    ) -> Option<LoweredMh> {
        let ret_kind = BasicKind::from_opt_field_type(ret_type);
        // Pure constant result with no side effects!
        if !self.has_side_effect
            && let MhVal::Const { value, kind } = result_val
            && *kind == ret_kind
            && ret_type.is_some()
        {
            let narrowed = narrow_const_return(value, ret_type?)?;
            return Some(LoweredMh::Constant { value: narrowed });
        }

        // Materialize return value and emit return opcode.
        self.push_val(result_val, ret_kind)?;
        let ret_insn = match ret_kind {
            BasicKind::Void => Instruction::Return,
            BasicKind::Int => Instruction::Ireturn,
            BasicKind::Long => Instruction::Lreturn,
            BasicKind::Float => Instruction::Freturn,
            BasicKind::Double => Instruction::Dreturn,
            BasicKind::Object => Instruction::Areturn,
        };
        self.code.push(ret_insn);

        // Patch symbolic branch offsets into exact JVM bytecode byte offsets.
        let pcs: Vec<usize> = Instruction::with_offsets(&self.code)
            .map(|(pc, _)| pc)
            .collect();
        for br in &self.pending_branches {
            let target_idx = (*self.labels.get(br.label_id)?)?;
            let branch_pc = *pcs.get(br.insn_idx)?;
            let target_pc = *pcs.get(target_idx)?;
            let delta =
                i16::try_from(i64::try_from(target_pc).ok()? - i64::try_from(branch_pc).ok()?)
                    .ok()?;
            let slot = self.code.get_mut(br.insn_idx)?;
            *slot = match br.kind {
                BranchKind::Ifeq => Instruction::Ifeq(delta),
                BranchKind::IfIcmpne => Instruction::If_icmpne(delta),
                BranchKind::Iflt => Instruction::Iflt(delta),
                BranchKind::Goto => Instruction::Goto(delta),
            };
        }

        let this_class = self.pool.add_class("java/lang/invoke/MhThunk").ok()?;
        let super_class = self.pool.add_class("java/lang/Object").ok()?;
        let name_index = self.pool.add_utf8("invoke").ok()?;
        let descriptor_index = self.pool.add_utf8(desc_str).ok()?;
        let code_name_index = self.pool.add_utf8("Code").ok()?;
        let mut method_def = CfMethod {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index,
            descriptor_index,
            attributes: Vec::new(),
        };
        let max_stack = self.code.max_stack(&self.pool).ok()?;
        let max_locals = self.next_local.max(
            self.code
                .max_locals(&self.pool, &method_def)
                .ok()
                .unwrap_or(self.next_local),
        );
        method_def.attributes.push(Attribute::Code {
            name_index: code_name_index,
            max_stack,
            max_locals,
            code: self.code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        });

        let class_file = Arc::new(ClassFile {
            version: JAVA_11,
            constant_pool: self.pool,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL,
            this_class,
            super_class,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: vec![method_def],
            attributes: Vec::new(),
            code_source_url: None,
        });

        let cf_method_ref = class_file.methods.first()?;
        let method = Arc::new(Method::from(&class_file, cf_method_ref).ok()?);
        let thunk_ctx = Arc::new(MhThunkContext {
            const_objects: self.const_objects,
            classes_by_cp: self.classes_by_cp,
            methods_by_cp: self.methods_by_cp,
            fields_by_cp: self.fields_by_cp,
            referenced_classes: self.referenced_classes,
            has_unloadable_refs: self.has_unloadable_refs,
        });
        let owner = Arc::new(CompiledClassOwner {
            class: caller_class.clone(),
            class_file,
            mh_thunk: Some(thunk_ctx),
        });
        Some(LoweredMh::SyntheticThunk { owner, method })
    }
}

/// Lowers any frozen `MethodHandle` graph for a fixed call-site signature into a constant, direct
/// constructor, direct method, or synthetic bytecode thunk ready for Cranelift Fast-JIT.
#[expect(
    clippy::too_many_arguments,
    reason = "lowering requires VM/thread/GC context, caller unloading policy, and exact call-site descriptor"
)]
pub(crate) async fn lower_method_handle(
    thread: &Arc<Thread>,
    gc: &Arc<GarbageCollector>,
    caller_class: &Arc<Class>,
    allow_unloadable: bool,
    target_mh: &Value,
    desc_str: &str,
    param_types: &[FieldType],
    ret_type: Option<&FieldType>,
) -> crate::Result<Option<LoweredMh>> {
    lower_method_handle_inner(
        thread,
        gc,
        caller_class,
        allow_unloadable,
        true,
        target_mh,
        desc_str,
        param_types,
        ret_type,
    )
    .await
}

/// Lowers a `MethodHandle` graph for a direct `MethodHandle.invokeExact`/`invokeBasic`/`invoke`
/// site (lowering constructors as standalone synthetic thunks so `CallIc::MH_FAST` dispatches
/// every handle shape uniformly).
#[expect(
    clippy::too_many_arguments,
    reason = "lowering requires VM/thread/GC context, caller unloading policy, and exact call-site descriptor"
)]
pub(crate) async fn lower_method_handle_for_invoke(
    thread: &Arc<Thread>,
    gc: &Arc<GarbageCollector>,
    caller_class: &Arc<Class>,
    allow_unloadable: bool,
    target_mh: &Value,
    desc_str: &str,
    param_types: &[FieldType],
    ret_type: Option<&FieldType>,
) -> crate::Result<Option<LoweredMh>> {
    lower_method_handle_inner(
        thread,
        gc,
        caller_class,
        allow_unloadable,
        false,
        target_mh,
        desc_str,
        param_types,
        ret_type,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper sharing lowering logic between invokedynamic and MethodHandle.invoke*"
)]
async fn lower_method_handle_inner(
    thread: &Arc<Thread>,
    gc: &Arc<GarbageCollector>,
    caller_class: &Arc<Class>,
    allow_unloadable: bool,
    allow_ctor_shortcut: bool,
    target_mh: &Value,
    desc_str: &str,
    param_types: &[FieldType],
    ret_type: Option<&FieldType>,
) -> crate::Result<Option<LoweredMh>> {
    // 1. Unwrap top-level immutable DelegatingMethodHandle wrappers (`CountingWrapper`,
    //    `AsVarargsCollector`, `WrappedMember`, non-TABLE_SWITCH `IntrinsicMethodHandle`).
    let unwrapped = unwrap_immutable_delegators(target_mh);

    // 2. Fast-path top-level DirectMethodHandle$Constructor -> LoweredMh::Constructor
    //    (preserves `IndyIc::CONSTRUCT_FAST` and Tier-2 Escape Analysis scalar replacement!).
    if allow_ctor_shortcut
        && let Some(ctor) =
            try_lower_top_constructor(thread, gc, caller_class, &unwrapped, param_types, ret_type)
                .await?
    {
        return Ok(Some(ctor));
    }

    // 3. Fast-path top-level DirectMethodHandle single method -> LoweredMh::DirectMethod
    //    (zero synthetic bytecode needed!).
    if let Some(direct) = try_lower_top_direct_method(
        thread,
        &unwrapped,
        desc_str,
        param_types,
        ret_type,
        allow_unloadable,
    )
    .await?
    {
        return Ok(Some(direct));
    }

    // 4. General recursive MethodHandle / LambdaForm bytecode lowering.
    let (mut emitter, param_vals) = MhEmitter::new(
        thread,
        allow_unloadable,
        caller_class.is_unloadable(),
        param_types,
    )?;
    let ret_kind = BasicKind::from_opt_field_type(ret_type);
    let Some(res) = emitter
        .lower_mh(unwrapped, &param_vals, ret_kind, 0, false)
        .await?
    else {
        return Ok(None);
    };
    Ok(emitter.finish(caller_class, desc_str, &res, ret_type))
}

/// Detects `OpenJDK`'s `CallSite.makeDynamicInvoker()` handle (`BoundMethodHandle$Species_LL`
/// binding `argL0 = MethodType` and `argL1 = Species_LL(DirectMethodHandle(CallSite.getTarget),
/// CallSite)`) for standard `CallSite` subclasses (`MutableCallSite`, `VolatileCallSite`,
/// `ConstantCallSite`).
///
/// Returns `(call_site_val, target_byte_offset, current_target_mh)` so `CallIc::MH_FAST` can
/// guard the lowered target against `*(call_site_ptr + target_byte_offset)` with immediate
/// `CallSite.setTarget()` visibility.
pub(crate) fn try_extract_dynamic_invoker_call_site(mh: &Value) -> Option<(Value, u32, Value)> {
    let unwrapped = unwrap_immutable_delegators(mh);
    let obj = unwrapped.as_object_ref().ok()?;
    if obj.class().name() != "java/lang/invoke/BoundMethodHandle$Species_LL" {
        return None;
    }
    let expected_mt = obj.value("argL0").ok().filter(|v| !v.is_null())?;
    if !expected_mt
        .as_object_ref()
        .is_ok_and(|o| o.class().name() == "java/lang/invoke/MethodType")
    {
        return None;
    }
    let getter_bmh = obj.value("argL1").ok().filter(|v| !v.is_null())?;
    let getter_obj = getter_bmh.as_object_ref().ok()?;
    if getter_obj.class().name() != "java/lang/invoke/BoundMethodHandle$Species_LL" {
        return None;
    }
    let dmh = getter_obj.value("argL0").ok().filter(|v| !v.is_null())?;
    let dmh_obj = dmh.as_object_ref().ok()?;
    if dmh_obj.class().name() != "java/lang/invoke/DirectMethodHandle" {
        return None;
    }
    let member = dmh_obj.value("member").ok().filter(|v| !v.is_null())?;
    let member_obj = member.as_object_ref().ok()?;
    let member_name = member_obj.value("name").ok()?.as_string().ok()?;
    if member_name != "getTarget" {
        return None;
    }
    let member_clazz = member_obj.value("clazz").ok().filter(|v| !v.is_null())?;
    if mirror_internal_name(&member_clazz).ok().as_deref() != Some("java/lang/invoke/CallSite") {
        return None;
    }
    let dmh_type = dmh_obj.value("type").ok().filter(|v| !v.is_null())?;
    if method_type_descriptor_sync(&dmh_type).as_deref()
        != Some("(Ljava/lang/invoke/CallSite;)Ljava/lang/invoke/MethodHandle;")
    {
        return None;
    }
    // Verify both BoundMethodHandle `LambdaForm`s match `CallSite.makeDynamicInvoker()`:
    // - `getter_bmh` has arity 1 (0 user args) and invokes `argL0(argL1)` (`invokeBasic`),
    // - outer `obj` checks exact type (`Invokers.checkExactType`) and invokes `MethodHandle.invokeBasic`.
    if !form_is_bound_zero_arg_getter(&getter_obj) || !form_is_dynamic_invoker(&obj) {
        return None;
    }
    let call_site = getter_obj.value("argL1").ok().filter(|v| !v.is_null())?;
    let cs_obj = call_site.as_object_ref().ok()?;
    let cs_cls = cs_obj.class();
    if !matches!(
        cs_cls.name(),
        "java/lang/invoke/MutableCallSite"
            | "java/lang/invoke/VolatileCallSite"
            | "java/lang/invoke/ConstantCallSite"
    ) {
        return None;
    }
    let layout = cs_cls.instance_layout().ok()?;
    let target_offset = layout
        .fields
        .iter()
        .zip(layout.slot_offsets.iter())
        .find_map(|(f, &off)| (f.name() == "target").then_some(off))?;
    let current_target = if cs_cls.name() == "java/lang/invoke/VolatileCallSite" {
        let slot = cs_cls.object_field_offset("target").ok()?;
        cs_obj
            .value_at_slot_ordered(slot, std::sync::atomic::Ordering::SeqCst)
            .ok()
            .filter(|v| !v.is_null())?
    } else {
        cs_obj.value("target").ok().filter(|v| !v.is_null())?
    };
    let actual_mt = current_target
        .as_object_ref()
        .ok()?
        .value("type")
        .ok()
        .filter(|v| !v.is_null())?;
    let expected_mt_ptr = match &expected_mt {
        Value::Object(Some(o)) => o.header_ptr(),
        _ => return None,
    };
    let actual_mt_ptr = match &actual_mt {
        Value::Object(Some(o)) => o.header_ptr(),
        _ => return None,
    };
    if expected_mt_ptr != actual_mt_ptr {
        return None;
    }
    Some((call_site, target_offset, current_target))
}

fn unwrap_immutable_delegators(mh: &Value) -> Value {
    let mut cur = mh.clone();
    for _ in 0..16 {
        let next = {
            let Ok(obj) = cur.as_object_ref() else {
                break;
            };
            match obj.class().name() {
                "java/lang/invoke/MethodHandleImpl$CountingWrapper"
                | "java/lang/invoke/MethodHandleImpl$AsVarargsCollector"
                | "java/lang/invoke/MethodHandleImpl$WrappedMember" => {
                    obj.value("target").ok().filter(|v| !v.is_null())
                }
                "java/lang/invoke/MethodHandleImpl$IntrinsicMethodHandle" => {
                    let is_table_switch = obj
                        .value("intrinsicName")
                        .ok()
                        .filter(|v| !v.is_null())
                        .and_then(|v| v.as_object_ref().ok()?.value("name").ok()?.as_string().ok())
                        .as_deref()
                        == Some("TABLE_SWITCH");
                    if is_table_switch {
                        None
                    } else {
                        obj.value("target").ok().filter(|v| !v.is_null())
                    }
                }
                _ => None,
            }
        };
        if let Some(n) = next {
            cur = n;
        } else {
            break;
        }
    }
    cur
}

fn extract_method_type_ptypes(mt_val: &Value) -> Option<Vec<Value>> {
    if mt_val.is_null() {
        return None;
    }
    let mt_obj = mt_val.as_object_ref().ok()?;
    if mt_obj.class().name() != "java/lang/invoke/MethodType" {
        return None;
    }
    let ptypes_val = mt_obj.value("ptypes").ok()?;
    let ptypes_ref = ptypes_val.as_reference().ok()?;
    let (_, mirrors) = ptypes_ref.as_class_vec_ref().ok()?;
    Some(mirrors)
}

fn extract_member_ptype_mirrors(member_val: &Value) -> Option<Vec<Value>> {
    let member_obj = member_val.as_object_ref().ok()?;
    let type_val = member_obj.value("type").ok().filter(|v| !v.is_null())?;
    if let Some(mirrors) = extract_method_type_ptypes(&type_val) {
        return Some(mirrors);
    }
    let arr_ref = type_val.as_reference().ok()?;
    let (_, elements) = arr_ref.as_class_vec_ref().ok()?;
    if elements.is_empty() {
        return None;
    }
    if elements.len() == 2
        && let Some(second) = elements.get(1)
        && let Ok(second_ref) = second.as_reference()
        && let Ok((_, ptypes)) = second_ref.as_class_vec_ref()
    {
        return Some(ptypes);
    }
    Some(elements.into_iter().skip(1).collect())
}

async fn resolve_param_class_no_init(
    thread: &Arc<Thread>,
    defining_class: &Arc<Class>,
    mirror: Option<&Value>,
    expected_name: &str,
) -> Option<Arc<Class>> {
    if let Some(m) = mirror
        && !m.is_null()
        && let Ok(cls) =
            ristretto_intrinsics::java::lang::class::get_class_no_init(&**thread, m).await
        && cls.name() == expected_name
    {
        return Some(cls);
    }
    let name = JavaStr::cow_from_str(expected_name);
    thread
        .load_referenced_class(defining_class, &name)
        .await
        .ok()
}

async fn try_lower_top_constructor(
    thread: &Arc<Thread>,
    gc: &Arc<GarbageCollector>,
    caller_class: &Arc<Class>,
    target_mh: &Value,
    param_types: &[FieldType],
    ret_type: Option<&FieldType>,
) -> crate::Result<Option<LoweredMh>> {
    if !matches!(ret_type, Some(FieldType::Object(_))) {
        return Ok(None);
    }
    let (instance_class_val, init_member, mh_ptype_mirrors) = {
        let Ok(mh_obj) = target_mh.as_object_ref() else {
            return Ok(None);
        };
        if mh_obj.class().name() != "java/lang/invoke/DirectMethodHandle$Constructor" {
            return Ok(None);
        }
        let Ok(ic) = mh_obj.value("instanceClass") else {
            return Ok(None);
        };
        let Ok(im) = mh_obj.value("initMethod") else {
            return Ok(None);
        };
        if ic.is_null() || im.is_null() {
            return Ok(None);
        }
        let mh_ptypes = mh_obj
            .value("type")
            .ok()
            .and_then(|mt| extract_method_type_ptypes(&mt));
        (ic, im, mh_ptypes)
    };

    let Ok(target_class) =
        ristretto_intrinsics::java::lang::class::get_class_no_init(&**thread, &instance_class_val)
            .await
    else {
        return Ok(None);
    };
    if is_holder_class(target_class.name()) || check_new_target(&target_class).is_err() {
        return Ok(None);
    }
    let layout = target_class.instance_layout()?;
    let instance_size = layout.instance_size;
    if layout.reference_kind.is_some()
        || (instance_size as usize) > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
    {
        return Ok(None);
    }
    let init_ptype_mirrors = extract_member_ptype_mirrors(&init_member);
    let Some((init_class, init_name, member_descriptor, _)) =
        extract_member_info(thread, &init_member).await
    else {
        return Ok(None);
    };
    if init_name != "<init>" || !Arc::ptr_eq(&init_class, &target_class) {
        return Ok(None);
    }
    let member_desc_java = JavaStr::cow_from_str(&member_descriptor);
    let Ok((m_params, m_ret)) = FieldType::parse_method_descriptor(&member_desc_java) else {
        return Ok(None);
    };
    if m_ret.is_some() || m_params.len() != param_types.len() {
        return Ok(None);
    }
    for (idx, (mp, ip)) in m_params.iter().zip(param_types.iter()).enumerate() {
        let mp_mirror = init_ptype_mirrors.as_ref().and_then(|m| m.get(idx));
        let ip_mirror = mh_ptype_mirrors.as_ref().and_then(|m| m.get(idx));
        if mp == ip {
            if matches!(mp, FieldType::Base(_)) {
                continue;
            }
            if matches!(mp, FieldType::Object(n) if n.as_str() == Some("java/lang/Object")) {
                continue;
            }
            if let (Some(Value::Object(Some(a))), Some(Value::Object(Some(b)))) =
                (mp_mirror, ip_mirror)
                && a.header_ptr() == b.header_ptr()
            {
                continue;
            }
        }
        let (
            FieldType::Object(_) | FieldType::Array(_),
            FieldType::Object(_) | FieldType::Array(_),
        ) = (mp, ip)
        else {
            return Ok(None);
        };
        let mp_name = match mp {
            FieldType::Object(n) => n.to_str_lossy().into_owned(),
            FieldType::Array(_) => mp.descriptor(),
            FieldType::Base(_) => return Ok(None),
        };
        if mp_name != "java/lang/Object" {
            let ip_name = match ip {
                FieldType::Object(n) => n.to_str_lossy().into_owned(),
                FieldType::Array(_) => ip.descriptor(),
                FieldType::Base(_) => return Ok(None),
            };
            let Some(mp_cls) =
                resolve_param_class_no_init(thread, &target_class, mp_mirror, &mp_name).await
            else {
                return Ok(None);
            };
            let Some(ip_cls) =
                resolve_param_class_no_init(thread, caller_class, ip_mirror, &ip_name).await
            else {
                return Ok(None);
            };
            if !Arc::ptr_eq(&mp_cls, &ip_cls)
                && !mp_cls.is_assignable_from(&**thread, &ip_cls).await?
            {
                return Ok(None);
            }
        }
    }
    let Ok(resolved) = target_class.resolve_method("<init>", &member_descriptor) else {
        return Ok(None);
    };
    if resolved.method.is_static() || !Arc::ptr_eq(&resolved.declaring_class, &target_class) {
        return Ok(None);
    }
    if !target_class.is_initialized()? {
        thread.initialize_class(&target_class).await?;
        if !target_class.is_initialized()? {
            return Ok(None);
        }
    }
    let type_id = target_class.gc_type_id(gc)?;
    Ok(Some(LoweredMh::Constructor {
        target_class,
        ctor_method: resolved.method,
        type_id,
        alloc_size: instance_size,
    }))
}

async fn try_lower_top_direct_method(
    thread: &Arc<Thread>,
    target_mh: &Value,
    desc_str: &str,
    param_types: &[FieldType],
    ret_type: Option<&FieldType>,
    allow_unloadable: bool,
) -> crate::Result<Option<LoweredMh>> {
    let (member_val, special_caller_mirror) = {
        let Ok(mh_obj) = target_mh.as_object_ref() else {
            return Ok(None);
        };
        let mh_cls_name = mh_obj.class().name();
        if !matches!(
            mh_cls_name,
            "java/lang/invoke/DirectMethodHandle"
                | "java/lang/invoke/DirectMethodHandle$Special"
                | "java/lang/invoke/DirectMethodHandle$EnsureInitialized"
        ) {
            return Ok(None);
        }
        let Ok(m) = mh_obj.value("member") else {
            return Ok(None);
        };
        if m.is_null() {
            return Ok(None);
        }
        let special_caller = if mh_cls_name == "java/lang/invoke/DirectMethodHandle$Special" {
            let Ok(caller) = mh_obj.value("caller") else {
                return Ok(None);
            };
            if caller.is_null() {
                return Ok(None);
            }
            Some(caller)
        } else {
            None
        };
        (m, special_caller)
    };

    let Some((target_class, member_name, member_descriptor, ref_kind)) =
        extract_member_info(thread, &member_val).await
    else {
        return Ok(None);
    };
    if is_holder_class(target_class.name()) {
        return Ok(None);
    }
    if let Some(caller_mirror) = &special_caller_mirror {
        let Ok(caller_cls) =
            ristretto_intrinsics::java::lang::class::get_class_no_init(&**thread, caller_mirror)
                .await
        else {
            return Ok(None);
        };
        // Interface or subclass `DirectMethodHandle$Special` handles require
        // `DirectMethodHandle$Special.checkReceiver` (JVM bytecode verification treats interface
        // types as `java/lang/Object` per JVMS §4.10.1.2, and subclass `caller` may be narrower
        // than `target_class`). Fall through to `MhEmitter` so `emit_dmh_check_receiver` runs.
        if caller_cls.is_interface() || !Arc::ptr_eq(&caller_cls, &target_class) {
            return Ok(None);
        }
    }

    let (resolved, has_receiver_null_check) = match ref_kind {
        ReferenceKind::InvokeStatic => {
            if member_descriptor != desc_str {
                return Ok(None);
            }
            let Ok(resolved) = target_class.resolve_method(&member_name, &member_descriptor) else {
                return Ok(None);
            };
            if !resolved.method.is_static() {
                return Ok(None);
            }
            if !resolved.declaring_class.is_initialized()? {
                thread.initialize_class(&resolved.declaring_class).await?;
                if !resolved.declaring_class.is_initialized()? {
                    return Ok(None);
                }
            }
            (resolved, false)
        }
        ReferenceKind::InvokeSpecial | ReferenceKind::InvokeVirtual => {
            if member_name == "<init>" || target_class.is_interface() {
                return Ok(None);
            }
            let Some(FieldType::Object(recv_name)) = param_types.first() else {
                return Ok(None);
            };
            if recv_name.as_str() != Some(target_class.name()) {
                return Ok(None);
            }
            let member_desc_java = JavaStr::cow_from_str(&member_descriptor);
            let Ok((m_params, m_ret)) = FieldType::parse_method_descriptor(&member_desc_java)
            else {
                return Ok(None);
            };
            if param_types.get(1..) != Some(m_params.as_slice()) || m_ret.as_ref() != ret_type {
                return Ok(None);
            }
            let Ok(resolved) = target_class.resolve_method(&member_name, &member_descriptor) else {
                return Ok(None);
            };
            if resolved.method.is_static() {
                return Ok(None);
            }
            let selected = if ref_kind == ReferenceKind::InvokeSpecial {
                let Ok(selected) = target_class.select_special_method(&target_class, &resolved)
                else {
                    return Ok(None);
                };
                selected
            } else {
                let class_final = target_class
                    .class_file()
                    .access_flags
                    .contains(ClassAccessFlags::FINAL);
                let method_final = resolved
                    .method
                    .access_flags()
                    .contains(MethodAccessFlags::FINAL);
                if !(class_final || method_final || resolved.method.is_private()) {
                    return Ok(None);
                }
                let Ok(selected) = target_class.select_concrete_method(&resolved) else {
                    return Ok(None);
                };
                selected
            };
            (selected, true)
        }
        _ => return Ok(None),
    };

    if !allow_unloadable && resolved.declaring_class.is_unloadable() {
        return Ok(None);
    }

    Ok(Some(LoweredMh::DirectMethod {
        target_class: resolved.declaring_class,
        target_method: resolved.method,
        has_receiver_null_check,
    }))
}

pub(super) fn is_holder_class(class_name: &str) -> bool {
    let normalized = class_name.replace('.', "/");
    matches!(
        normalized.as_str(),
        "java/lang/invoke/DirectMethodHandle$Holder"
            | "java/lang/invoke/DelegatingMethodHandle$Holder"
            | "java/lang/invoke/Invokers$Holder"
            | "java/lang/invoke/LambdaForm$Holder"
            | "java/lang/invoke/MethodHandle"
    ) || normalized.starts_with("java/lang/invoke/LambdaForm$")
}

fn mirror_internal_name(mirror: &Value) -> ristretto_classloader::Result<String> {
    let name = mirror.as_object_ref()?.value("name")?.as_string()?;
    Ok(name.replace('.', "/"))
}

fn method_type_descriptor_sync(method_type: &Value) -> Option<String> {
    let mt = method_type.as_object_ref().ok()?;
    if let Ok(cached) = mt.value("methodDescriptor")
        && !cached.is_null()
        && let Ok(s) = cached.as_string()
    {
        return Some(s);
    }
    let rtype = mt.value("rtype").ok()?;
    if rtype.is_null() {
        return None;
    }
    let rname = mirror_internal_name(&rtype).ok()?;
    let ptypes = mt.value("ptypes").ok()?;
    let mut desc = String::with_capacity(32);
    desc.push('(');
    if !ptypes.is_null() {
        let ptypes_ref = ptypes.as_reference().ok()?;
        let (_, elements) = ptypes_ref.as_class_vec_ref().ok()?;
        for elem in elements {
            let pname = mirror_internal_name(&elem).ok()?;
            desc.push_str(&Class::convert_to_descriptor(&pname));
        }
    }
    desc.push(')');
    desc.push_str(&Class::convert_to_descriptor(&rname));
    Some(desc)
}

async fn resolve_member_descriptor_fast(
    thread: &Arc<Thread>,
    member_type_val: Option<Value>,
    member_desc_val: Option<Value>,
    is_field: bool,
) -> Option<String> {
    if let Some(type_val) = member_type_val
        && !type_val.is_null()
    {
        if let Ok(s) = type_val.as_string() {
            return Some(s);
        }
        let cls_name = type_val
            .as_object_ref()
            .ok()
            .map(|o| o.class().name().to_owned());
        if cls_name.as_deref() == Some("java/lang/invoke/MethodType") {
            if let Some(s) = method_type_descriptor_sync(&type_val) {
                return Some(s);
            }
            let val = thread
                .try_invoke(
                    "java/lang/invoke/MethodType",
                    "toMethodDescriptorString()Ljava/lang/String;",
                    &[type_val],
                )
                .await
                .ok()?;
            return val.as_string().ok();
        }
        if is_field && cls_name.as_deref() == Some("java/lang/Class") {
            let name = mirror_internal_name(&type_val).ok()?;
            return Some(Class::convert_to_descriptor(&name));
        }
        if let Ok(arr_ref) = type_val.as_reference()
            && let Ok((_, elements)) = arr_ref.as_class_vec_ref()
            && !elements.is_empty()
        {
            let rname = mirror_internal_name(elements.first()?).ok()?;
            let mut desc = String::with_capacity(32);
            desc.push('(');
            if elements.len() == 2
                && let Some(second) = elements.get(1)
                && let Ok(second_ref) = second.as_reference()
                && let Ok((_, ptypes)) = second_ref.as_class_vec_ref()
            {
                for param in ptypes {
                    let pname = mirror_internal_name(&param).ok()?;
                    desc.push_str(&Class::convert_to_descriptor(&pname));
                }
            } else {
                for param in elements.iter().skip(1) {
                    let pname = mirror_internal_name(param).ok()?;
                    desc.push_str(&Class::convert_to_descriptor(&pname));
                }
            }
            desc.push(')');
            desc.push_str(&Class::convert_to_descriptor(&rname));
            return Some(desc);
        }
    }
    member_desc_val.and_then(|v| v.as_string().ok())
}

pub(crate) async fn extract_member_info(
    thread: &Arc<Thread>,
    member_val: &Value,
) -> Option<(Arc<Class>, String, String, ReferenceKind)> {
    let (clazz_val, member_type, name, member_desc, flags) = {
        let member = member_val.as_object_ref().ok()?;
        let clazz = member.value("clazz").ok()?;
        if clazz.is_null() {
            return None;
        }
        let mtype = member.value("type").ok();
        let name = member.value("name").ok()?.as_string().ok()?;
        let mdesc = member.value("descriptor").ok();
        let flags = member.value("flags").ok()?.as_i32().ok()?;
        (clazz, mtype, name, mdesc, flags)
    };
    let ref_kind_bits = (flags
        & (MemberNameFlags::REFERENCE_KIND_MASK.bits()
            << MemberNameFlags::REFERENCE_KIND_SHIFT.bits()))
        >> MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
    let ref_kind = ReferenceKind::try_from(u8::try_from(ref_kind_bits).ok()?).ok()?;
    let is_field = matches!(
        ref_kind,
        ReferenceKind::GetField
            | ReferenceKind::PutField
            | ReferenceKind::GetStatic
            | ReferenceKind::PutStatic
    );
    let target_class =
        ristretto_intrinsics::java::lang::class::get_class_no_init(&**thread, &clazz_val)
            .await
            .ok()?;
    let desc = resolve_member_descriptor_fast(thread, member_type, member_desc, is_field).await?;
    Some((target_class, name, desc, ref_kind))
}

fn is_primitive_class_mirror(val: &Value) -> bool {
    let Ok(name) = mirror_internal_name(val) else {
        return false;
    };
    matches!(
        name.as_str(),
        "boolean" | "byte" | "char" | "short" | "int" | "long" | "float" | "double"
    )
}

fn method_type_param_is_primitive(mt: &Value) -> Option<Vec<bool>> {
    let mt_ref = mt.as_object_ref().ok()?;
    if mt_ref.class().name() != "java/lang/invoke/MethodType" {
        return None;
    }
    let ptypes = mt_ref.value("ptypes").ok()?;
    if ptypes.is_null() {
        return Some(Vec::new());
    }
    let arr_ref = ptypes.as_reference().ok()?;
    let (_, elems) = arr_ref.as_class_vec_ref().ok()?;
    Some(elems.iter().map(is_primitive_class_mirror).collect())
}

fn member_name_param_is_primitive(member: &Value) -> Option<Vec<bool>> {
    let m_ref = member.as_object_ref().ok()?;
    let flags = m_ref.value("flags").ok()?.as_i32().ok()?;
    let is_field = (flags & MemberNameFlags::IS_FIELD.bits()) != 0;
    let is_ctor = (flags & MemberNameFlags::IS_CONSTRUCTOR.bits()) != 0;
    let is_static = (flags & i32::from(MethodAccessFlags::STATIC.bits())) != 0;
    let rk_bits = (flags
        & (MemberNameFlags::REFERENCE_KIND_MASK.bits()
            << MemberNameFlags::REFERENCE_KIND_SHIFT.bits()))
        >> MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
    let ref_kind = u8::try_from(rk_bits)
        .ok()
        .and_then(|v| ReferenceKind::try_from(v).ok());

    let member_type = m_ref.value("type").ok().filter(|v| !v.is_null());
    let member_desc = m_ref
        .value("descriptor")
        .ok()
        .filter(|v| !v.is_null())
        .and_then(|v| v.as_string().ok());

    if is_field {
        let field_is_prim = if let Some(tv) = &member_type {
            if tv
                .as_object_ref()
                .is_ok_and(|o| o.class().name() == "java/lang/String")
            {
                tv.as_string()
                    .ok()
                    .and_then(|d| FieldType::parse(&d).ok())
                    .is_some_and(|ft| matches!(ft, FieldType::Base(_)))
            } else {
                is_primitive_class_mirror(tv)
            }
        } else if let Some(d) = &member_desc {
            FieldType::parse(d).is_ok_and(|ft| matches!(ft, FieldType::Base(_)))
        } else {
            return None;
        };
        return match ref_kind {
            Some(ReferenceKind::GetStatic) => Some(Vec::new()),
            Some(ReferenceKind::PutStatic) => Some(vec![field_is_prim]),
            Some(ReferenceKind::GetField) => Some(vec![false]),
            Some(ReferenceKind::PutField) => Some(vec![false, field_is_prim]),
            _ => None,
        };
    }

    let mut params = if let Some(tv) = &member_type {
        if let Some(p) = method_type_param_is_primitive(tv) {
            p
        } else if tv
            .as_object_ref()
            .is_ok_and(|o| o.class().name() == "java/lang/String")
        {
            let d = tv.as_string().ok()?;
            let (ps, _) = FieldType::parse_method_descriptor(&JavaStr::cow_from_str(&d)).ok()?;
            ps.iter()
                .map(|ft| matches!(ft, FieldType::Base(_)))
                .collect()
        } else if let Ok(arr_ref) = tv.as_reference()
            && let Ok((_, elems)) = arr_ref.as_class_vec_ref()
            && !elems.is_empty()
        {
            if elems.len() == 2
                && let Some(second) = elems.get(1)
                && let Ok(s_ref) = second.as_reference()
                && let Ok((_, ptypes)) = s_ref.as_class_vec_ref()
            {
                ptypes.iter().map(is_primitive_class_mirror).collect()
            } else {
                elems
                    .iter()
                    .skip(1)
                    .map(is_primitive_class_mirror)
                    .collect()
            }
        } else {
            return None;
        }
    } else if let Some(d) = &member_desc {
        let (ps, _) = FieldType::parse_method_descriptor(&JavaStr::cow_from_str(d)).ok()?;
        ps.iter()
            .map(|ft| matches!(ft, FieldType::Base(_)))
            .collect()
    } else {
        return None;
    };

    let is_new_invoke_special =
        is_ctor && matches!(ref_kind, Some(ReferenceKind::NewInvokeSpecial));
    if !is_new_invoke_special && !is_static {
        params.insert(0, false);
    }
    Some(params)
}

fn named_function_param_kinds(
    function: &Value,
    member: Option<&Value>,
    resolved_handle: Option<&Value>,
    intrinsic_name: Option<&str>,
    name_kind: BasicKind,
) -> Option<Vec<bool>> {
    if let Ok(func_ref) = function.as_object_ref()
        && let Ok(fn_type) = func_ref.value("type")
        && !fn_type.is_null()
        && let Some(p) = method_type_param_is_primitive(&fn_type)
    {
        return Some(p);
    }
    if let Some(handle) = resolved_handle
        && let Ok(h_ref) = handle.as_object_ref()
        && let Ok(h_type) = h_ref.value("type")
        && !h_type.is_null()
        && let Some(p) = method_type_param_is_primitive(&h_type)
    {
        return Some(p);
    }
    if let Some(m) = member
        && let Some(p) = member_name_param_is_primitive(m)
    {
        return Some(p);
    }
    if intrinsic_name == Some("IDENTITY") {
        return Some(vec![matches!(
            name_kind,
            BasicKind::Int | BasicKind::Long | BasicKind::Float | BasicKind::Double
        )]);
    }
    None
}

fn resolve_const_arg(arg_val: &Value, expects_primitive: bool) -> Option<MhVal> {
    if arg_val.is_null() {
        return Some(MhVal::Const {
            value: Value::Object(None),
            kind: BasicKind::Object,
        });
    }
    if expects_primitive && let Ok(obj) = arg_val.as_object_ref() {
        match obj.class().name() {
            "java/lang/Integer"
            | "java/lang/Boolean"
            | "java/lang/Byte"
            | "java/lang/Short"
            | "java/lang/Character" => {
                let v = obj.value("value").ok()?.as_i32().ok()?;
                return Some(MhVal::Const {
                    value: Value::Int(v),
                    kind: BasicKind::Int,
                });
            }
            "java/lang/Long" => {
                let v = obj.value("value").ok()?.as_i64().ok()?;
                return Some(MhVal::Const {
                    value: Value::Long(v),
                    kind: BasicKind::Long,
                });
            }
            "java/lang/Float" => {
                let v = obj.value("value").ok()?.as_f32().ok()?;
                return Some(MhVal::Const {
                    value: Value::Float(v),
                    kind: BasicKind::Float,
                });
            }
            "java/lang/Double" => {
                let v = obj.value("value").ok()?.as_f64().ok()?;
                return Some(MhVal::Const {
                    value: Value::Double(v),
                    kind: BasicKind::Double,
                });
            }
            _ => {}
        }
    }
    let kind = match arg_val {
        Value::Int(_) => BasicKind::Int,
        Value::Long(_) => BasicKind::Long,
        Value::Float(_) => BasicKind::Float,
        Value::Double(_) => BasicKind::Double,
        Value::Object(_) => BasicKind::Object,
        Value::Unused => return None,
    };
    Some(MhVal::Const {
        value: arg_val.clone(),
        kind,
    })
}

fn narrow_const_return(value: &Value, ret_type: &FieldType) -> Option<Value> {
    match (ret_type, value) {
        (FieldType::Base(BaseType::Boolean), Value::Int(v)) => Some(Value::Int(v & 1)),
        (FieldType::Base(BaseType::Byte), Value::Int(v)) => Some(Value::Int(i32::from(*v as i8))),
        (FieldType::Base(BaseType::Char), Value::Int(v)) => Some(Value::Int(i32::from(*v as u16))),
        (FieldType::Base(BaseType::Short), Value::Int(v)) => Some(Value::Int(i32::from(*v as i16))),
        (FieldType::Base(BaseType::Int), Value::Int(v)) => Some(Value::Int(*v)),
        (FieldType::Base(BaseType::Long), Value::Long(v)) => Some(Value::Long(*v)),
        (FieldType::Base(BaseType::Float), Value::Float(v)) => Some(Value::Float(*v)),
        (FieldType::Base(BaseType::Double), Value::Double(v)) => Some(Value::Double(*v)),
        (FieldType::Object(_) | FieldType::Array(_), Value::Object(_)) => Some(value.clone()),
        _ => None,
    }
}

/// Verifies that `sub_mh` is a `MethodHandle` whose `form.vmentry` matches `member_val` (either by
/// object identity or by declaring class + method name) before recursively lowering a holder call.
fn sub_mh_vmentry_matches(
    sub_mh: &Value,
    member_val: &Value,
    member_cls_name: &str,
    member_name: &str,
) -> bool {
    let Ok(sub_obj) = sub_mh.as_object_ref() else {
        return false;
    };
    let Ok(form_val) = sub_obj.value("form") else {
        return false;
    };
    if form_val.is_null() {
        return false;
    }
    let Ok(form_obj) = form_val.as_object_ref() else {
        return false;
    };
    let Ok(vmentry_val) = form_obj.value("vmentry") else {
        return false;
    };
    if vmentry_val.is_null() {
        return false;
    }
    if let (Value::Object(Some(a)), Value::Object(Some(b))) = (&vmentry_val, member_val)
        && a.header_ptr() == b.header_ptr()
    {
        return true;
    }
    let Ok(vm_obj) = vmentry_val.as_object_ref() else {
        return false;
    };
    let vm_name = vm_obj.value("name").ok().and_then(|v| v.as_string().ok());
    let vm_cls = vm_obj
        .value("clazz")
        .ok()
        .and_then(|v| mirror_internal_name(&v).ok());
    vm_name.as_deref() == Some(member_name) && vm_cls.as_deref() == Some(member_cls_name)
}

fn name_member_cls_and_method(name_val: &Value) -> Option<(String, String)> {
    let name_obj = name_val.as_object_ref().ok()?;
    let func_val = name_obj.value("function").ok().filter(|v| !v.is_null())?;
    let func_obj = func_val.as_object_ref().ok()?;
    let member_val = func_obj.value("member").ok().filter(|v| !v.is_null())?;
    let member_obj = member_val.as_object_ref().ok()?;
    let cls_val = member_obj.value("clazz").ok().filter(|v| !v.is_null())?;
    let cls_name = mirror_internal_name(&cls_val).ok()?;
    let mname = member_obj.value("name").ok()?.as_string().ok()?;
    Some((cls_name, mname))
}

fn form_is_bound_zero_arg_getter(bmh_obj: &ristretto_classloader::FlatObjectView<'_>) -> bool {
    let Ok(form_val) = bmh_obj.value("form") else {
        return false;
    };
    if form_val.is_null() {
        return false;
    }
    let Ok(form_obj) = form_val.as_object_ref() else {
        return false;
    };
    let Ok(arity) = form_obj.value("arity").and_then(|v| v.as_i32()) else {
        return false;
    };
    let Ok(result) = form_obj.value("result").and_then(|v| v.as_i32()) else {
        return false;
    };
    if arity != 1 || result < 1 {
        return false;
    }
    let Ok(names_val) = form_obj.value("names") else {
        return false;
    };
    let Ok(names_ref) = names_val.as_reference() else {
        return false;
    };
    let Ok((_, names)) = names_ref.as_class_vec_ref() else {
        return false;
    };
    let Ok(res_idx) = usize::try_from(result) else {
        return false;
    };
    if names.len() > 6 || res_idx >= names.len() {
        return false;
    }
    for name_val in names.iter().skip(1) {
        let Some((cls, mname)) = name_member_cls_and_method(name_val) else {
            return false;
        };
        let allowed = (cls == "java/lang/invoke/BoundMethodHandle$Species_LL"
            && matches!(mname.as_str(), "argL0" | "argL1"))
            || (cls == "java/lang/invoke/MethodHandle" && mname == "invokeBasic")
            || (cls == "java/lang/invoke/Invokers" && mname == "checkCustomized");
        if !allowed {
            return false;
        }
    }
    names
        .get(res_idx)
        .and_then(name_member_cls_and_method)
        .is_some_and(|(cls, mname)| {
            cls == "java/lang/invoke/MethodHandle" && mname == "invokeBasic"
        })
}

fn form_is_dynamic_invoker(bmh_obj: &ristretto_classloader::FlatObjectView<'_>) -> bool {
    let Ok(form_val) = bmh_obj.value("form") else {
        return false;
    };
    if form_val.is_null() {
        return false;
    }
    let Ok(form_obj) = form_val.as_object_ref() else {
        return false;
    };
    let Ok(arity) = form_obj.value("arity").and_then(|v| v.as_i32()) else {
        return false;
    };
    let Ok(result) = form_obj.value("result").and_then(|v| v.as_i32()) else {
        return false;
    };
    let (Ok(arity_u), Ok(res_idx)) = (usize::try_from(arity), usize::try_from(result)) else {
        return false;
    };
    if arity_u < 1 || res_idx < arity_u {
        return false;
    }
    let Ok(names_val) = form_obj.value("names") else {
        return false;
    };
    let Ok(names_ref) = names_val.as_reference() else {
        return false;
    };
    let Ok((_, names)) = names_ref.as_class_vec_ref() else {
        return false;
    };
    if res_idx >= names.len() || names.len() > arity_u + 8 {
        return false;
    }
    let mut saw_check_exact = false;
    let mut invoke_basic_count = 0usize;
    for name_val in names.iter().skip(arity_u) {
        let Some((cls, mname)) = name_member_cls_and_method(name_val) else {
            return false;
        };
        if cls == "java/lang/invoke/Invokers" && mname == "checkExactType" {
            saw_check_exact = true;
            continue;
        }
        if cls == "java/lang/invoke/MethodHandle" && mname == "invokeBasic" {
            invoke_basic_count += 1;
            continue;
        }
        let allowed = (cls == "java/lang/invoke/BoundMethodHandle$Species_LL"
            && matches!(mname.as_str(), "argL0" | "argL1"))
            || (cls == "java/lang/invoke/Invokers" && mname == "checkCustomized");
        if !allowed {
            return false;
        }
    }
    saw_check_exact
        && invoke_basic_count == 2
        && names
            .get(res_idx)
            .and_then(name_member_cls_and_method)
            .is_some_and(|(cls, mname)| {
                cls == "java/lang/invoke/MethodHandle" && mname == "invokeBasic"
            })
}

/// Returns `true` if `mirror` represents a class safe to reference from `caller_class`'s IC
/// (permanent or in the exact same unloadable defining `ClassLoader`).
async fn class_mirror_safe_for_caller_ic(
    thread: &Arc<Thread>,
    caller_class: &Class,
    mirror: &Value,
) -> bool {
    if mirror.is_null() {
        return true;
    }
    match ristretto_intrinsics::java::lang::class::get_class_no_init(&**thread, mirror).await {
        Ok(cls) => super::target_safe_for_caller_ic(caller_class, &cls),
        Err(_) => false,
    }
}

/// Returns `true` if every parameter and return `Class<?>` in `mt_val` is safe to reference from
/// `caller_class`'s IC (permanent or same unloadable `ClassLoader`).
pub(crate) async fn method_type_safe_for_caller_ic(
    thread: &Arc<Thread>,
    caller_class: &Class,
    mt_val: &Value,
) -> bool {
    let mirrors: Vec<Value> = {
        let Ok(mt_obj) = mt_val.as_object_ref() else {
            return false;
        };
        if mt_obj.class().name() != "java/lang/invoke/MethodType" {
            return false;
        }
        let mut out = Vec::new();
        if let Ok(rtype) = mt_obj.value("rtype") {
            out.push(rtype);
        }
        if let Ok(ptypes) = mt_obj.value("ptypes")
            && let Ok(ptypes_ref) = ptypes.as_reference()
            && let Ok((_, elems)) = ptypes_ref.as_class_vec_ref()
        {
            out.extend(elems);
        }
        out
    };
    for mirror in &mirrors {
        if !class_mirror_safe_for_caller_ic(thread, caller_class, mirror).await {
            return false;
        }
    }
    true
}

/// Returns `true` if every `Class<?>` / `MethodType` referenced by `MemberName.type` is safe to
/// reference from `caller_class`'s IC (permanent or same unloadable `ClassLoader`).
pub(crate) async fn member_type_safe_for_caller_ic(
    thread: &Arc<Thread>,
    caller_class: &Class,
    type_val: &Value,
) -> bool {
    if type_val.is_null() || type_val.as_string().is_ok() {
        return true;
    }
    let obj_cname = type_val
        .as_object_ref()
        .ok()
        .map(|obj| obj.class().name().to_owned());
    if let Some(cname) = obj_cname {
        if cname == "java/lang/invoke/MethodType" {
            return method_type_safe_for_caller_ic(thread, caller_class, type_val).await;
        }
        if cname == "java/lang/Class" {
            return class_mirror_safe_for_caller_ic(thread, caller_class, type_val).await;
        }
        return false;
    }
    let mirrors: Vec<Value> = {
        let Ok(arr_ref) = type_val.as_reference() else {
            return false;
        };
        let Ok((_, elems)) = arr_ref.as_class_vec_ref() else {
            return false;
        };
        let mut out = Vec::new();
        for elem in elems {
            if let Ok(sub_ref) = elem.as_reference()
                && let Ok((_, sub_elems)) = sub_ref.as_class_vec_ref()
            {
                out.extend(sub_elems);
            } else {
                out.push(elem);
            }
        }
        out
    };
    for mirror in &mirrors {
        if !class_mirror_safe_for_caller_ic(thread, caller_class, mirror).await {
            return false;
        }
    }
    true
}

/// Returns `true` if `mirror` represents an unloadable class (or cannot be resolved).
async fn class_mirror_is_unloadable(thread: &Arc<Thread>, mirror: &Value) -> bool {
    if mirror.is_null() {
        return false;
    }
    match ristretto_intrinsics::java::lang::class::get_class_no_init(&**thread, mirror).await {
        Ok(cls) => cls.is_unloadable(),
        Err(_) => true,
    }
}

/// Returns `true` if any parameter or return `Class<?>` in `mt_val` is unloadable.
pub(crate) async fn method_type_references_unloadable(
    thread: &Arc<Thread>,
    mt_val: &Value,
) -> bool {
    let mirrors: Vec<Value> = {
        let Ok(mt_obj) = mt_val.as_object_ref() else {
            return true;
        };
        if mt_obj.class().name() != "java/lang/invoke/MethodType" {
            return true;
        }
        let mut out = Vec::new();
        if let Ok(rtype) = mt_obj.value("rtype") {
            out.push(rtype);
        }
        if let Ok(ptypes) = mt_obj.value("ptypes")
            && let Ok(ptypes_ref) = ptypes.as_reference()
            && let Ok((_, elems)) = ptypes_ref.as_class_vec_ref()
        {
            out.extend(elems);
        }
        out
    };
    for mirror in &mirrors {
        if class_mirror_is_unloadable(thread, mirror).await {
            return true;
        }
    }
    false
}

/// Returns `true` if a `MemberName.type` value (`MethodType`, `Class`, `Object[]`, or `String`)
/// references an unloadable class.
pub(crate) async fn member_type_references_unloadable(
    thread: &Arc<Thread>,
    type_val: &Value,
) -> bool {
    if type_val.is_null() || type_val.as_string().is_ok() {
        return false;
    }
    let obj_cname = type_val
        .as_object_ref()
        .ok()
        .map(|obj| obj.class().name().to_owned());
    if let Some(cname) = obj_cname {
        if cname == "java/lang/invoke/MethodType" {
            return method_type_references_unloadable(thread, type_val).await;
        }
        if cname == "java/lang/Class" {
            return class_mirror_is_unloadable(thread, type_val).await;
        }
        return true;
    }
    let mirrors: Vec<Value> = {
        let Ok(arr_ref) = type_val.as_reference() else {
            return true;
        };
        let Ok((_, elems)) = arr_ref.as_class_vec_ref() else {
            return true;
        };
        let mut out = Vec::new();
        for elem in elems {
            if let Ok(sub_ref) = elem.as_reference()
                && let Ok((_, sub_elems)) = sub_ref.as_class_vec_ref()
            {
                out.extend(sub_elems);
            } else {
                out.push(elem);
            }
        }
        out
    };
    for mirror in &mirrors {
        if class_mirror_is_unloadable(thread, mirror).await {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::JavaObject;
    use ristretto_classfile::JAVA_8;

    fn make_int_method(
        pool: &mut ConstantPool<'static>,
        name: &str,
        value: i8,
    ) -> crate::Result<CfMethod> {
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8(name)?;
        let desc_idx = pool.add_utf8("()I")?;
        Ok(CfMethod {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack: 1,
                max_locals: 1,
                code: vec![Instruction::Bipush(value), Instruction::Ireturn],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        })
    }

    #[expect(
        clippy::too_many_lines,
        reason = "registers interface, base, and subclass fixtures to verify DirectMethodHandle$Special lowering gates"
    )]
    #[tokio::test]
    async fn try_lower_top_direct_method_gates_special_caller_and_interfaces() -> crate::Result<()>
    {
        let (_vm, thread) = crate::test::thread().await?;
        let object_cls = thread.class("java/lang/Object").await?;

        // 1. Interface with default method `ping()I`.
        let iface = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("DmhSpecialGateIface")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let ping = make_int_method(&mut pool, "ping", 11)?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC
                        | ClassAccessFlags::INTERFACE
                        | ClassAccessFlags::ABSTRACT,
                    this_class: this_cls,
                    super_class: super_cls,
                    methods: vec![ping],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls.clone()))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };

        // 2. Concrete base class with `ping()I` and subclass overriding `ping()I`.
        let base_cls = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("DmhSpecialGateBase")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let ping = make_int_method(&mut pool, "ping", 22)?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    methods: vec![ping],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };
        let sub_cls = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("DmhSpecialGateSub")?;
            let super_cls = pool.add_class("DmhSpecialGateBase")?;
            let ping = make_int_method(&mut pool, "ping", 33)?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    methods: vec![ping],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(base_cls.clone()))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let int_mirror = thread.class("int").await?.to_object(&thread).await?;
        let mt_void_int = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[int_mirror],
            )
            .await?;

        let iface_mirror = iface.to_object(&thread).await?;
        let base_mirror = base_cls.to_object(&thread).await?;
        let sub_mirror = sub_cls.to_object(&thread).await?;
        let ping_str = "ping".to_object(&thread).await?;

        // Case 1: Interface DirectMethodHandle$Special must NOT take the direct shortcut.
        let iface_special = thread
            .try_invoke(
                lookup_cls.name(),
                "findSpecial(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    iface_mirror.clone(),
                    ping_str.clone(),
                    mt_void_int.clone(),
                    iface_mirror,
                ],
            )
            .await?;
        assert_eq!(
            iface_special.as_object_ref()?.class().name(),
            "java/lang/invoke/DirectMethodHandle$Special"
        );
        let iface_params = [FieldType::Object(
            JavaStr::cow_from_str("DmhSpecialGateIface").into_owned(),
        )];
        let ret_int = FieldType::Base(BaseType::Int);
        assert!(
            try_lower_top_direct_method(
                &thread,
                &iface_special,
                "(LDmhSpecialGateIface;)I",
                &iface_params,
                Some(&ret_int),
                true,
            )
            .await?
            .is_none(),
            "interface DirectMethodHandle$Special must fall through to MhEmitter for checkReceiver"
        );

        // Case 2: Subclass special caller (`caller = Sub`, `target = Base`) must NOT take the
        // direct shortcut even when descriptor matches `Base` (caller != target).
        let sub_special = thread
            .try_invoke(
                lookup_cls.name(),
                "findSpecial(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    base_mirror.clone(),
                    ping_str.clone(),
                    mt_void_int.clone(),
                    sub_mirror,
                ],
            )
            .await?;
        assert_eq!(
            sub_special.as_object_ref()?.class().name(),
            "java/lang/invoke/DirectMethodHandle$Special"
        );
        let base_params = [FieldType::Object(
            JavaStr::cow_from_str("DmhSpecialGateBase").into_owned(),
        )];
        assert!(
            try_lower_top_direct_method(
                &thread,
                &sub_special,
                "(LDmhSpecialGateBase;)I",
                &base_params,
                Some(&ret_int),
                true,
            )
            .await?
            .is_none(),
            "DirectMethodHandle$Special with caller != target_class must fall through for checkReceiver"
        );

        // Case 3: Non-interface DirectMethodHandle$Special with `caller == target_class` is
        // eligible for direct lowering when the verified receiver type matches `target_class`.
        let same_special = thread
            .try_invoke(
                lookup_cls.name(),
                "findSpecial(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup,
                    base_mirror.clone(),
                    ping_str,
                    mt_void_int,
                    base_mirror,
                ],
            )
            .await?;
        assert_eq!(
            same_special.as_object_ref()?.class().name(),
            "java/lang/invoke/DirectMethodHandle$Special"
        );
        let lowered = try_lower_top_direct_method(
            &thread,
            &same_special,
            "(LDmhSpecialGateBase;)I",
            &base_params,
            Some(&ret_int),
            true,
        )
        .await?;
        assert!(
            matches!(
                lowered,
                Some(LoweredMh::DirectMethod {
                    has_receiver_null_check: true,
                    ..
                })
            ),
            "same-class non-interface DirectMethodHandle$Special should lower directly"
        );
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "defines custom-loader base/sub/holder classes with <clinit> sentinels to verify constructor lowering respects defining loaders without eager initialization"
    )]
    #[tokio::test]
    async fn try_lower_top_constructor_uses_defining_loader_without_clinit() -> crate::Result<()> {
        use ristretto_classfile::{Field, FieldAccessFlags, JAVA_7};
        use ristretto_classloader::Reference;
        use ristretto_types::ClassRegistry;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        let url_arr_cls = thread.class("[Ljava/net/URL;").await?;
        let empty_urls =
            Value::new_object(gc, Reference::try_from((url_arr_cls, Vec::<Value>::new()))?);
        let loader1 = thread
            .object(
                "java/net/URLClassLoader",
                "[Ljava/net/URL;",
                std::slice::from_ref(&empty_urls),
            )
            .await?;
        let loader2 = thread
            .object(
                "java/net/URLClassLoader",
                "[Ljava/net/URL;",
                std::slice::from_ref(&empty_urls),
            )
            .await?;

        let define_in_loader = |loader: Value, java_name: &'static str, cf: ClassFile<'static>| {
            let thr = thread.clone();
            let vm_ref = vm.clone();
            async move {
                let mut bytes = Vec::new();
                cf.to_bytes(&mut bytes)?;
                let len = i32::try_from(bytes.len())
                    .map_err(|e| crate::Error::InternalError(e.to_string()))?;
                let signed: Vec<i8> = bytes.into_iter().map(u8::cast_signed).collect();
                let byte_arr =
                    Value::new_object(vm_ref.garbage_collector(), Reference::from(signed));
                let mirror = thr
                    .try_invoke(
                        "java/lang/ClassLoader",
                        "defineClass(Ljava/lang/String;[BII)Ljava/lang/Class;",
                        &[
                            loader,
                            java_name.to_object(&thr).await?,
                            byte_arr,
                            Value::Int(0),
                            Value::Int(len),
                        ],
                    )
                    .await?;
                let cls = ClassRegistry::for_vm(&*vm_ref)?
                    .class(&mirror)
                    .ok_or_else(|| {
                        crate::Error::InternalError(format!("missing registered class {java_name}"))
                    })?;
                Ok::<(Arc<Class>, Value), crate::Error>((cls, mirror))
            }
        };

        let make_sentinel_class = |this_name: &'static str, super_name: &'static str| {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class(this_name)?;
            let super_cls = pool.add_class(super_name)?;
            let flag_name = pool.add_utf8("INITIALIZED")?;
            let bool_desc = pool.add_utf8("Z")?;
            let flag_fref = pool.add_field_ref(this_cls, "INITIALIZED", "Z")?;
            let code_idx = pool.add_utf8("Code")?;
            let clinit_name = pool.add_utf8("<clinit>")?;
            let void_desc = pool.add_utf8("()V")?;
            let clinit = CfMethod {
                access_flags: MethodAccessFlags::STATIC,
                name_index: clinit_name,
                descriptor_index: void_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_idx,
                    max_stack: 1,
                    max_locals: 0,
                    code: vec![
                        Instruction::Iconst_1,
                        Instruction::Putstatic(flag_fref),
                        Instruction::Return,
                    ],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            };
            Ok::<ClassFile<'static>, crate::Error>(ClassFile {
                version: JAVA_7,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class: this_cls,
                super_class: super_cls,
                fields: vec![Field {
                    access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                    name_index: flag_name,
                    descriptor_index: bool_desc,
                    field_type: FieldType::Base(BaseType::Boolean),
                    attributes: Vec::new(),
                }],
                methods: vec![clinit],
                ..Default::default()
            })
        };

        // Loader 1: CtorParamBase, CtorParamSub extends CtorParamBase, CtorHolder(CtorParamBase), CtorCaller
        let (l1_base, l1_base_mirror) = define_in_loader(
            loader1.clone(),
            "CtorParamBase",
            make_sentinel_class("CtorParamBase", "java/lang/Object")?,
        )
        .await?;
        let (l1_sub, l1_sub_mirror) = define_in_loader(
            loader1.clone(),
            "CtorParamSub",
            make_sentinel_class("CtorParamSub", "CtorParamBase")?,
        )
        .await?;
        let (l1_holder, l1_holder_mirror) = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("CtorHolder")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let obj_init = pool.add_method_ref(super_cls, "<init>", "()V")?;
            let code_idx = pool.add_utf8("Code")?;
            let init_name = pool.add_utf8("<init>")?;
            let init_desc = pool.add_utf8("(LCtorParamBase;)V")?;
            let ctor = CfMethod {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: init_name,
                descriptor_index: init_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_idx,
                    max_stack: 1,
                    max_locals: 2,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokespecial(obj_init),
                        Instruction::Return,
                    ],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            };
            define_in_loader(
                loader1.clone(),
                "CtorHolder",
                ClassFile {
                    version: JAVA_7,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    methods: vec![ctor],
                    ..Default::default()
                },
            )
            .await?
        };
        let (l1_caller, _) = define_in_loader(
            loader1.clone(),
            "CtorCaller",
            make_sentinel_class("CtorCaller", "java/lang/Object")?,
        )
        .await?;

        // Loader 2: unrelated same-named CtorParamSub extending Object + CtorCaller
        let (l2_sub, _) = define_in_loader(
            loader2.clone(),
            "CtorParamSub",
            make_sentinel_class("CtorParamSub", "java/lang/Object")?,
        )
        .await?;
        let (l2_caller, _) = define_in_loader(
            loader2.clone(),
            "CtorCaller",
            make_sentinel_class("CtorCaller", "java/lang/Object")?,
        )
        .await?;

        assert!(!l1_base.is_initialized()?);
        assert!(!l1_sub.is_initialized()?);
        assert!(!l2_sub.is_initialized()?);

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let void_mirror = thread.class("void").await?.to_object(&thread).await?;
        let mt_base_void = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[void_mirror, l1_base_mirror],
            )
            .await?;
        let dmh_ctor = thread
            .try_invoke(
                lookup_cls.name(),
                "findConstructor(Ljava/lang/Class;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup, l1_holder_mirror.clone(), mt_base_void],
            )
            .await?;
        assert_eq!(
            dmh_ctor.as_object_ref()?.class().name(),
            "java/lang/invoke/DirectMethodHandle$Constructor"
        );

        let sub_param = [FieldType::Object(
            JavaStr::cow_from_str("CtorParamSub").into_owned(),
        )];
        let ret_holder = FieldType::Object(JavaStr::cow_from_str("CtorHolder").into_owned());

        // 1. Custom-loader caller with compatible `CtorParamSub extends CtorParamBase` MUST lower
        //    successfully without initializing either parameter class.
        let lowered_ok = try_lower_top_constructor(
            &thread,
            gc,
            &l1_caller,
            &dmh_ctor,
            &sub_param,
            Some(&ret_holder),
        )
        .await?;
        assert!(
            matches!(lowered_ok, Some(LoweredMh::Constructor { .. })),
            "same custom-loader subclass parameter should lower to Constructor"
        );
        assert!(
            !l1_base.is_initialized()?,
            "constructor parameter base class must not be initialized during lowering"
        );
        assert!(
            !l1_sub.is_initialized()?,
            "constructor parameter subclass must not be initialized during lowering"
        );

        // 2. Also test the `MethodType.ptypes` mirror fast-path via `viewAsType` narrowing
        //    `(L1/CtorParamBase;)L1/CtorHolder;` -> `(L1/CtorParamSub;)L1/CtorHolder;`.
        let mt_sub_holder = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[l1_holder_mirror, l1_sub_mirror],
            )
            .await?;
        let narrowed_dmh_ctor = thread
            .try_invoke(
                "java/lang/invoke/MethodHandle",
                "viewAsType(Ljava/lang/invoke/MethodType;Z)Ljava/lang/invoke/MethodHandle;",
                &[dmh_ctor.clone(), mt_sub_holder, Value::Int(0)],
            )
            .await?;
        let lowered_mirror = try_lower_top_constructor(
            &thread,
            gc,
            &l1_caller,
            &narrowed_dmh_ctor,
            &sub_param,
            Some(&ret_holder),
        )
        .await?;
        assert!(
            matches!(lowered_mirror, Some(LoweredMh::Constructor { .. })),
            "narrowed DirectMethodHandle$Constructor should lower via MethodType.ptypes mirrors"
        );
        assert!(!l1_base.is_initialized()?);
        assert!(!l1_sub.is_initialized()?);

        // 3. Different custom-loader caller whose `CtorParamSub` does NOT extend `l1_base` MUST
        //    be rejected without initializing `l2_sub` or `l1_base`.
        let lowered_wrong_loader = try_lower_top_constructor(
            &thread,
            gc,
            &l2_caller,
            &dmh_ctor,
            &sub_param,
            Some(&ret_holder),
        )
        .await?;
        assert!(
            lowered_wrong_loader.is_none(),
            "unrelated same-named class from a different class loader must not match"
        );
        assert!(!l1_base.is_initialized()?);
        assert!(!l2_sub.is_initialized()?);

        let _ = (l1_holder, loader1, loader2);
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "registers BeingInitialized and Failed fixtures to verify all lowering paths reject uninitialized/failed targets"
    )]
    #[tokio::test]
    async fn lowering_rejects_being_initialized_and_failed_classes() -> crate::Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let object_cls = thread.class("java/lang/Object").await?;

        let make_target_class = |name: &'static str, ret_val: i8| {
            let thr = thread.clone();
            let obj = object_cls.clone();
            async move {
                let mut pool = ConstantPool::default();
                let this_cls = pool.add_class(name)?;
                let super_cls = pool.add_class("java/lang/Object")?;
                let obj_init = pool.add_method_ref(super_cls, "<init>", "()V")?;
                let code_idx = pool.add_utf8("Code")?;
                let init_name = pool.add_utf8("<init>")?;
                let void_desc = pool.add_utf8("()V")?;
                let ctor = CfMethod {
                    access_flags: MethodAccessFlags::PUBLIC,
                    name_index: init_name,
                    descriptor_index: void_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_idx,
                        max_stack: 1,
                        max_locals: 1,
                        code: vec![
                            Instruction::Aload_0,
                            Instruction::Invokespecial(obj_init),
                            Instruction::Return,
                        ],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                };
                let ping_name = pool.add_utf8("ping")?;
                let int_desc = pool.add_utf8("()I")?;
                let ping = CfMethod {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: ping_name,
                    descriptor_index: int_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_idx,
                        max_stack: 1,
                        max_locals: 0,
                        code: vec![Instruction::Bipush(ret_val), Instruction::Ireturn],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                };
                let cls = Class::from(
                    None,
                    ClassFile {
                        version: JAVA_8,
                        constant_pool: pool,
                        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                        this_class: this_cls,
                        super_class: super_cls,
                        methods: vec![ctor, ping],
                        ..Default::default()
                    },
                )?;
                cls.set_parent(Some(obj))?;
                cls.finalize_field_layout()?;
                thr.register_class(cls.clone()).await?;
                Ok::<Arc<Class>, crate::Error>(cls)
            }
        };

        let active_cls = make_target_class("MhLowerClinitActive", 42).await?;
        let failed_cls = make_target_class("MhLowerClinitFailed", 99).await?;

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let void_mirror = thread.class("void").await?.to_object(&thread).await?;
        let int_mirror = thread.class("int").await?.to_object(&thread).await?;
        let mt_void = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[void_mirror],
            )
            .await?;
        let mt_int = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                std::slice::from_ref(&int_mirror),
            )
            .await?;
        let ping_str = "ping".to_object(&thread).await?;

        let active_mirror = active_cls.to_object(&thread).await?;
        let active_ctor_mh = thread
            .try_invoke(
                lookup_cls.name(),
                "findConstructor(Ljava/lang/Class;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup.clone(), active_mirror.clone(), mt_void.clone()],
            )
            .await?;
        let active_static_mh = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup.clone(), active_mirror, ping_str.clone(), mt_int.clone()],
            )
            .await?;

        let failed_mirror = failed_cls.to_object(&thread).await?;
        let failed_ctor_mh = thread
            .try_invoke(
                lookup_cls.name(),
                "findConstructor(Ljava/lang/Class;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup.clone(), failed_mirror.clone(), mt_void],
            )
            .await?;
        let failed_static_mh = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup, failed_mirror, ping_str, mt_int],
            )
            .await?;

        // Wrap static handles in `MethodHandles.dropArguments` so they bypass
        // `try_lower_top_direct_method` and exercise `MhEmitter::lower_member_call` directly.
        let class_arr_cls = thread.class("[Ljava/lang/Class;").await?;
        let int_class_arr = Value::new_object(
            gc,
            ristretto_classloader::Reference::try_from((class_arr_cls, vec![int_mirror]))?,
        );
        let active_wrapped_static = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "dropArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[active_static_mh.clone(), Value::Int(0), int_class_arr.clone()],
            )
            .await?;
        let failed_wrapped_static = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "dropArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[failed_static_mh.clone(), Value::Int(0), int_class_arr],
            )
            .await?;

        // Simulate current thread currently executing `<clinit>` for `active_cls`.
        active_cls.begin_initialization(thread.logical_thread_id())?;
        let active_ret =
            FieldType::Object(JavaStr::cow_from_str("MhLowerClinitActive").into_owned());
        let int_ft = FieldType::Base(BaseType::Int);

        assert!(
            try_lower_top_constructor(
                &thread,
                gc,
                &object_cls,
                &active_ctor_mh,
                &[],
                Some(&active_ret),
            )
            .await?
            .is_none(),
            "try_lower_top_constructor must return None while target is BeingInitialized"
        );
        assert!(
            lower_method_handle(
                &thread,
                gc,
                &object_cls,
                true,
                &active_ctor_mh,
                "()LMhLowerClinitActive;",
                &[],
                Some(&active_ret),
            )
            .await?
            .is_none(),
            "lower_method_handle must not fall through to MhEmitter thunk while constructor target is BeingInitialized"
        );
        assert!(
            lower_method_handle_for_invoke(
                &thread,
                gc,
                &object_cls,
                true,
                &active_ctor_mh,
                "()LMhLowerClinitActive;",
                &[],
                Some(&active_ret),
            )
            .await?
            .is_none(),
            "lower_method_handle_for_invoke must return None while constructor target is BeingInitialized"
        );
        assert!(
            try_lower_top_direct_method(
                &thread,
                &active_static_mh,
                "()I",
                &[],
                Some(&int_ft),
                true,
            )
            .await?
            .is_none(),
            "try_lower_top_direct_method must return None while static declaring class is BeingInitialized"
        );
        assert!(
            lower_method_handle(
                &thread,
                gc,
                &object_cls,
                true,
                &active_static_mh,
                "()I",
                &[],
                Some(&int_ft),
            )
            .await?
            .is_none(),
            "lower_method_handle must not fall through to MhEmitter thunk while static target is BeingInitialized"
        );
        assert!(
            lower_method_handle(
                &thread,
                gc,
                &object_cls,
                true,
                &active_wrapped_static,
                "(I)I",
                std::slice::from_ref(&int_ft),
                Some(&int_ft),
            )
            .await?
            .is_none(),
            "MhEmitter::lower_member_call must reject InvokeStatic while declaring class is BeingInitialized"
        );

        // Once `<clinit>` completes, lowering succeeds normally.
        active_cls.complete_initialization()?;
        assert!(matches!(
            try_lower_top_constructor(
                &thread,
                gc,
                &object_cls,
                &active_ctor_mh,
                &[],
                Some(&active_ret),
            )
            .await?,
            Some(LoweredMh::Constructor { .. })
        ));
        assert!(matches!(
            try_lower_top_direct_method(
                &thread,
                &active_static_mh,
                "()I",
                &[],
                Some(&int_ft),
                true,
            )
            .await?,
            Some(LoweredMh::DirectMethod { .. })
        ));

        // Transition `failed_cls` to `Failed` and verify MhEmitter refuses to lower it while
        // top-level shortcuts propagate `NoClassDefFoundError`.
        failed_cls.begin_initialization(thread.logical_thread_id())?;
        failed_cls.fail_initialization("synthetic <clinit> failure".to_owned())?;
        let failed_ret =
            FieldType::Object(JavaStr::cow_from_str("MhLowerClinitFailed").into_owned());

        assert!(
            try_lower_top_constructor(
                &thread,
                gc,
                &object_cls,
                &failed_ctor_mh,
                &[],
                Some(&failed_ret),
            )
            .await
            .is_err(),
            "try_lower_top_constructor must propagate initialization error for Failed class"
        );
        assert!(
            try_lower_top_direct_method(
                &thread,
                &failed_static_mh,
                "()I",
                &[],
                Some(&int_ft),
                true,
            )
            .await
            .is_err(),
            "try_lower_top_direct_method must propagate initialization error for Failed class"
        );
        assert!(
            lower_method_handle_for_invoke(
                &thread,
                gc,
                &object_cls,
                true,
                &failed_ctor_mh,
                "()LMhLowerClinitFailed;",
                &[],
                Some(&failed_ret),
            )
            .await?
            .is_none(),
            "MhEmitter::lower_direct_mh must return None for Failed constructor target"
        );
        assert!(
            lower_method_handle(
                &thread,
                gc,
                &object_cls,
                true,
                &failed_wrapped_static,
                "(I)I",
                std::slice::from_ref(&int_ft),
                Some(&int_ft),
            )
            .await?
            .is_none(),
            "MhEmitter::lower_member_call must return None for Failed InvokeStatic declaring class"
        );

        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "defines Super and Sub with conflicting <init>()V to test DirectMethodHandle$Constructor serialization handles"
    )]
    #[tokio::test]
    async fn serialization_constructor_rejects_mismatched_init_class() -> crate::Result<()> {
        use ristretto_classfile::{Field, FieldAccessFlags};
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let object_cls = thread.class("java/lang/Object").await?;

        // Super defines `public int tag` and `public SerCtorSuper() { super(); this.tag = 42; }`.
        let super_cls = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("SerCtorSuper")?;
            let obj_cls_ref = pool.add_class("java/lang/Object")?;
            let obj_init = pool.add_method_ref(obj_cls_ref, "<init>", "()V")?;
            let tag_name = pool.add_utf8("tag")?;
            let int_desc = pool.add_utf8("I")?;
            let tag_fref = pool.add_field_ref(this_cls, "tag", "I")?;
            let code_idx = pool.add_utf8("Code")?;
            let init_name = pool.add_utf8("<init>")?;
            let void_desc = pool.add_utf8("()V")?;
            let ctor = CfMethod {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: init_name,
                descriptor_index: void_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_idx,
                    max_stack: 2,
                    max_locals: 1,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokespecial(obj_init),
                        Instruction::Aload_0,
                        Instruction::Bipush(42),
                        Instruction::Putfield(tag_fref),
                        Instruction::Return,
                    ],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            };
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: obj_cls_ref,
                    fields: vec![Field {
                        access_flags: FieldAccessFlags::PUBLIC,
                        name_index: tag_name,
                        descriptor_index: int_desc,
                        field_type: FieldType::Base(BaseType::Int),
                        attributes: Vec::new(),
                    }],
                    methods: vec![ctor],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls.clone()))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };

        // Sub extends Super and defines its own `public SerCtorSub() { super(); this.tag = 99; }`.
        let sub_cls = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("SerCtorSub")?;
            let sup_cls_ref = pool.add_class("SerCtorSuper")?;
            let sup_init = pool.add_method_ref(sup_cls_ref, "<init>", "()V")?;
            let tag_fref = pool.add_field_ref(this_cls, "tag", "I")?;
            let code_idx = pool.add_utf8("Code")?;
            let init_name = pool.add_utf8("<init>")?;
            let void_desc = pool.add_utf8("()V")?;
            let ctor = CfMethod {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: init_name,
                descriptor_index: void_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_idx,
                    max_stack: 2,
                    max_locals: 1,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokespecial(sup_init),
                        Instruction::Aload_0,
                        Instruction::Bipush(99),
                        Instruction::Putfield(tag_fref),
                        Instruction::Return,
                    ],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            };
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: sup_cls_ref,
                    methods: vec![ctor],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(super_cls.clone()))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let class_arr_cls = thread.class("[Ljava/lang/Class;").await?;
        let empty_params = Value::new_object(
            gc,
            Reference::try_from((class_arr_cls, Vec::<Value>::new()))?,
        );

        let sub_mirror = sub_cls.to_object(&thread).await?;
        let super_mirror = super_cls.to_object(&thread).await?;
        let obj_mirror = object_cls.to_object(&thread).await?;

        let super_ctor = thread
            .try_invoke(
                "java/lang/Class",
                "getDeclaredConstructor([Ljava/lang/Class;)Ljava/lang/reflect/Constructor;",
                &[super_mirror, empty_params.clone()],
            )
            .await?;
        let obj_ctor = thread
            .try_invoke(
                "java/lang/Class",
                "getDeclaredConstructor([Ljava/lang/Class;)Ljava/lang/reflect/Constructor;",
                &[obj_mirror, empty_params],
            )
            .await?;

        let ser_super_mh = thread
            .try_invoke(
                lookup_cls.name(),
                "serializableConstructor(Ljava/lang/Class;Ljava/lang/reflect/Constructor;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup.clone(), sub_mirror.clone(), super_ctor],
            )
            .await?;
        let ser_obj_mh = thread
            .try_invoke(
                lookup_cls.name(),
                "serializableConstructor(Ljava/lang/Class;Ljava/lang/reflect/Constructor;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup, sub_mirror, obj_ctor],
            )
            .await?;

        assert_eq!(
            ser_super_mh.as_object_ref()?.class().name(),
            "java/lang/invoke/DirectMethodHandle$Constructor"
        );
        assert_eq!(
            ser_obj_mh.as_object_ref()?.class().name(),
            "java/lang/invoke/DirectMethodHandle$Constructor"
        );

        let sub_ret = FieldType::Object(JavaStr::cow_from_str("SerCtorSub").into_owned());
        for (label, mh) in [
            ("Super.<init>()V", &ser_super_mh),
            ("Object.<init>()V", &ser_obj_mh),
        ] {
            assert!(
                try_lower_top_constructor(&thread, gc, &object_cls, mh, &[], Some(&sub_ret))
                    .await?
                    .is_none(),
                "try_lower_top_constructor must reject serialization constructor ({label})"
            );
            assert!(
                lower_method_handle(
                    &thread,
                    gc,
                    &object_cls,
                    true,
                    mh,
                    "()LSerCtorSub;",
                    &[],
                    Some(&sub_ret),
                )
                .await?
                .is_none(),
                "lower_method_handle must reject serialization constructor ({label})"
            );
            assert!(
                lower_method_handle_for_invoke(
                    &thread,
                    gc,
                    &object_cls,
                    true,
                    mh,
                    "()LSerCtorSub;",
                    &[],
                    Some(&sub_ret),
                )
                .await?
                .is_none(),
                "lower_method_handle_for_invoke must reject serialization constructor ({label})"
            );
        }

        // Executing the handles must allocate `SerCtorSub` and run only `Super.<init>` /
        // `Object.<init>`, never `SerCtorSub.<init>`.
        let super_inst = thread
            .try_invoke(
                "java/lang/invoke/MethodHandle",
                "invokeWithArguments([Ljava/lang/Object;)Ljava/lang/Object;",
                &[
                    ser_super_mh,
                    Value::new_object(
                        gc,
                        Reference::try_from((
                            thread.class("[Ljava/lang/Object;").await?,
                            Vec::<Value>::new(),
                        ))?,
                    ),
                ],
            )
            .await?;
        let super_inst_obj = super_inst.as_object_ref()?;
        assert_eq!(super_inst_obj.class().name(), "SerCtorSub");
        assert_eq!(super_inst_obj.value("tag")?.as_i32()?, 42);
        drop(super_inst_obj);

        let obj_inst = thread
            .try_invoke(
                "java/lang/invoke/MethodHandle",
                "invokeWithArguments([Ljava/lang/Object;)Ljava/lang/Object;",
                &[
                    ser_obj_mh,
                    Value::new_object(
                        gc,
                        Reference::try_from((
                            thread.class("[Ljava/lang/Object;").await?,
                            Vec::<Value>::new(),
                        ))?,
                    ),
                ],
            )
            .await?;
        let obj_inst_obj = obj_inst.as_object_ref()?;
        assert_eq!(obj_inst_obj.class().name(), "SerCtorSub");
        assert_eq!(obj_inst_obj.value("tag")?.as_i32()?, 0);

        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exercises all mh_compile descriptor, primitive-param, const-arg, unloadable, and form-shape helpers"
    )]
    #[tokio::test]
    async fn mh_compile_helper_predicates_and_descriptors() -> crate::Result<()> {
        use ristretto_classloader::{Object, Reference};

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        // 1. BasicKind::from_basic_type_val across ints, BasicType enum values, and invalid inputs.
        let bt_cls = thread
            .class("java/lang/invoke/LambdaForm$BasicType")
            .await?;
        assert_eq!(
            BasicKind::from_basic_type_val(&Value::Int(0)),
            Some(BasicKind::Object)
        );
        assert_eq!(
            BasicKind::from_basic_type_val(&Value::Int(1)),
            Some(BasicKind::Int)
        );
        assert_eq!(
            BasicKind::from_basic_type_val(&Value::Int(2)),
            Some(BasicKind::Long)
        );
        assert_eq!(
            BasicKind::from_basic_type_val(&Value::Int(3)),
            Some(BasicKind::Float)
        );
        assert_eq!(
            BasicKind::from_basic_type_val(&Value::Int(4)),
            Some(BasicKind::Double)
        );
        assert_eq!(
            BasicKind::from_basic_type_val(&Value::Int(5)),
            Some(BasicKind::Void)
        );
        assert_eq!(BasicKind::from_basic_type_val(&Value::Int(99)), None);
        assert_eq!(
            BasicKind::from_basic_type_val(&bt_cls.static_value("L_TYPE")?),
            Some(BasicKind::Object)
        );
        assert_eq!(
            BasicKind::from_basic_type_val(&bt_cls.static_value("I_TYPE")?),
            Some(BasicKind::Int)
        );
        assert_eq!(
            BasicKind::from_basic_type_val(&bt_cls.static_value("J_TYPE")?),
            Some(BasicKind::Long)
        );
        assert_eq!(
            BasicKind::from_basic_type_val(&bt_cls.static_value("F_TYPE")?),
            Some(BasicKind::Float)
        );
        assert_eq!(
            BasicKind::from_basic_type_val(&bt_cls.static_value("D_TYPE")?),
            Some(BasicKind::Double)
        );
        assert_eq!(
            BasicKind::from_basic_type_val(&bt_cls.static_value("V_TYPE")?),
            Some(BasicKind::Void)
        );
        let not_bt = "nope".to_object(&thread).await?;
        assert_eq!(BasicKind::from_basic_type_val(&not_bt), None);

        // Mirrors & arrays for descriptor / param-kind / unloadable helpers.
        let int_mirror = thread.class("int").await?.to_object(&thread).await?;
        let long_mirror = thread.class("long").await?.to_object(&thread).await?;
        let str_mirror = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let obj_mirror = thread
            .class("java/lang/Object")
            .await?
            .to_object(&thread)
            .await?;
        let cls_arr_cls = thread.class("[Ljava/lang/Class;").await?;
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;

        let ptypes_arr = Value::new_object(
            gc,
            Reference::try_from((
                cls_arr_cls.clone(),
                vec![int_mirror.clone(), str_mirror.clone()],
            ))?,
        );
        let nested_type = Value::new_object(
            gc,
            Reference::try_from((
                obj_arr_cls.clone(),
                vec![obj_mirror.clone(), ptypes_arr.clone()],
            ))?,
        );
        let flat_type = Value::new_object(
            gc,
            Reference::try_from((
                obj_arr_cls.clone(),
                vec![int_mirror.clone(), str_mirror.clone(), long_mirror.clone()],
            ))?,
        );

        // 2. resolve_member_descriptor_fast
        let desc_str = "(I)V".to_object(&thread).await?;
        assert_eq!(
            resolve_member_descriptor_fast(&thread, Some(desc_str.clone()), None, false)
                .await
                .as_deref(),
            Some("(I)V")
        );
        assert_eq!(
            resolve_member_descriptor_fast(&thread, Some(int_mirror.clone()), None, true)
                .await
                .as_deref(),
            Some("I")
        );
        assert_eq!(
            resolve_member_descriptor_fast(&thread, Some(str_mirror.clone()), None, true)
                .await
                .as_deref(),
            Some("Ljava/lang/String;")
        );
        assert_eq!(
            resolve_member_descriptor_fast(&thread, Some(nested_type.clone()), None, false)
                .await
                .as_deref(),
            Some("(ILjava/lang/String;)Ljava/lang/Object;")
        );
        assert_eq!(
            resolve_member_descriptor_fast(&thread, Some(flat_type.clone()), None, false)
                .await
                .as_deref(),
            Some("(Ljava/lang/String;J)I")
        );
        assert_eq!(
            resolve_member_descriptor_fast(&thread, None, Some(desc_str.clone()), false)
                .await
                .as_deref(),
            Some("(I)V")
        );

        let mt_val = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[int_mirror.clone(), str_mirror.clone()],
            )
            .await?;
        assert_eq!(
            resolve_member_descriptor_fast(&thread, Some(mt_val.clone()), None, false)
                .await
                .as_deref(),
            Some("(Ljava/lang/String;)I")
        );

        // 3. member_name_param_is_primitive & extract_member_ptype_mirrors
        let mn_cls = {
            use ristretto_classfile::{Field, FieldAccessFlags};
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("SyntheticMemberNameDesc")?;
            let obj_cls_ref = pool.add_class("java/lang/Object")?;
            let f_flags = pool.add_utf8("flags")?;
            let d_int = pool.add_utf8("I")?;
            let f_type = pool.add_utf8("type")?;
            let d_obj = pool.add_utf8("Ljava/lang/Object;")?;
            let f_desc = pool.add_utf8("descriptor")?;
            let d_str = pool.add_utf8("Ljava/lang/String;")?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: obj_cls_ref,
                    fields: vec![
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: f_flags,
                            descriptor_index: d_int,
                            field_type: FieldType::Base(BaseType::Int),
                            attributes: Vec::new(),
                        },
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: f_type,
                            descriptor_index: d_obj,
                            field_type: FieldType::Object(
                                JavaStr::cow_from_str("java/lang/Object").into_owned(),
                            ),
                            attributes: Vec::new(),
                        },
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: f_desc,
                            descriptor_index: d_str,
                            field_type: FieldType::Object(
                                JavaStr::cow_from_str("java/lang/String").into_owned(),
                            ),
                            attributes: Vec::new(),
                        },
                    ],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(thread.class("java/lang/Object").await?))?;
            cls.finalize_field_layout()?;
            cls
        };
        let make_member = |flags: i32, type_val: Value, desc_val: Value| -> crate::Result<Value> {
            let mut obj = Object::new(mn_cls.clone())?;
            obj.set_value("flags", Value::Int(flags))?;
            obj.set_value("type", type_val)?;
            obj.set_value("descriptor", desc_val)?;
            Ok(Value::new_object(gc, Reference::Object(obj)))
        };
        let rk_shift = MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
        let field_flag = MemberNameFlags::IS_FIELD.bits();
        let get_static = field_flag | (i32::from(ReferenceKind::GetStatic.kind()) << rk_shift);
        let put_static = field_flag | (i32::from(ReferenceKind::PutStatic.kind()) << rk_shift);
        let get_field = field_flag | (i32::from(ReferenceKind::GetField.kind()) << rk_shift);
        let put_field = field_flag | (i32::from(ReferenceKind::PutField.kind()) << rk_shift);
        let int_field_desc = "I".to_object(&thread).await?;
        let str_field_desc = "Ljava/lang/String;".to_object(&thread).await?;

        assert_eq!(
            member_name_param_is_primitive(&make_member(
                get_static,
                int_mirror.clone(),
                Value::Object(None)
            )?),
            Some(vec![])
        );
        assert_eq!(
            member_name_param_is_primitive(&make_member(
                put_static,
                int_field_desc.clone(),
                Value::Object(None)
            )?),
            Some(vec![true])
        );
        assert_eq!(
            member_name_param_is_primitive(&make_member(
                put_static,
                str_mirror.clone(),
                Value::Object(None)
            )?),
            Some(vec![false])
        );
        assert_eq!(
            member_name_param_is_primitive(&make_member(
                get_field,
                Value::Object(None),
                int_field_desc.clone()
            )?),
            Some(vec![false])
        );
        assert_eq!(
            member_name_param_is_primitive(&make_member(
                put_field,
                Value::Object(None),
                str_field_desc
            )?),
            Some(vec![false, false])
        );
        assert_eq!(
            member_name_param_is_primitive(&make_member(
                put_field,
                Value::Object(None),
                Value::Object(None)
            )?),
            None
        );

        let static_m = MemberNameFlags::IS_METHOD.bits()
            | i32::from(MethodAccessFlags::STATIC.bits())
            | (i32::from(ReferenceKind::InvokeStatic.kind()) << rk_shift);
        let inst_m = MemberNameFlags::IS_METHOD.bits()
            | (i32::from(ReferenceKind::InvokeVirtual.kind()) << rk_shift);
        let ctor_m = MemberNameFlags::IS_CONSTRUCTOR.bits()
            | (i32::from(ReferenceKind::NewInvokeSpecial.kind()) << rk_shift);
        let mdesc_str = "(ILjava/lang/String;)V".to_object(&thread).await?;

        assert_eq!(
            member_name_param_is_primitive(&make_member(
                static_m,
                mt_val.clone(),
                Value::Object(None)
            )?),
            Some(vec![false])
        );
        assert_eq!(
            member_name_param_is_primitive(&make_member(
                static_m,
                mdesc_str.clone(),
                Value::Object(None)
            )?),
            Some(vec![true, false])
        );
        assert_eq!(
            member_name_param_is_primitive(&make_member(
                static_m,
                nested_type.clone(),
                Value::Object(None)
            )?),
            Some(vec![true, false])
        );
        assert_eq!(
            member_name_param_is_primitive(&make_member(
                inst_m,
                flat_type.clone(),
                Value::Object(None)
            )?),
            Some(vec![false, false, true])
        );
        assert_eq!(
            member_name_param_is_primitive(&make_member(ctor_m, Value::Object(None), mdesc_str)?),
            Some(vec![true, false])
        );
        assert_eq!(
            member_name_param_is_primitive(&make_member(
                static_m,
                Value::Object(None),
                Value::Object(None)
            )?),
            None
        );

        let mn_nested = make_member(static_m, nested_type.clone(), Value::Object(None))?;
        let mn_flat = make_member(static_m, flat_type.clone(), Value::Object(None))?;
        let mn_mt = make_member(static_m, mt_val.clone(), Value::Object(None))?;
        let mn_empty = make_member(
            static_m,
            Value::new_object(gc, Reference::try_from((obj_arr_cls.clone(), vec![]))?),
            Value::Object(None),
        )?;
        assert_eq!(
            extract_member_ptype_mirrors(&mn_mt).map(|v| v.len()),
            Some(1)
        );
        assert_eq!(
            extract_member_ptype_mirrors(&mn_nested).map(|v| v.len()),
            Some(2)
        );
        assert_eq!(
            extract_member_ptype_mirrors(&mn_flat).map(|v| v.len()),
            Some(2)
        );
        assert!(extract_member_ptype_mirrors(&mn_empty).is_none());

        // 4. named_function_param_kinds
        let id_mh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&int_mirror),
            )
            .await?;
        assert_eq!(
            named_function_param_kinds(
                &Value::Object(None),
                None,
                Some(&id_mh),
                None,
                BasicKind::Int
            ),
            Some(vec![true])
        );
        assert_eq!(
            named_function_param_kinds(
                &Value::Object(None),
                Some(&mn_nested),
                None,
                None,
                BasicKind::Object
            ),
            Some(vec![true, false])
        );
        assert_eq!(
            named_function_param_kinds(
                &Value::Object(None),
                None,
                None,
                Some("IDENTITY"),
                BasicKind::Long
            ),
            Some(vec![true])
        );
        assert_eq!(
            named_function_param_kinds(
                &Value::Object(None),
                None,
                None,
                Some("IDENTITY"),
                BasicKind::Object
            ),
            Some(vec![false])
        );
        assert_eq!(
            named_function_param_kinds(&Value::Object(None), None, None, None, BasicKind::Object),
            None
        );

        // 5. resolve_const_arg & narrow_const_return
        assert!(matches!(
            resolve_const_arg(&Value::Object(None), true),
            Some(MhVal::Const {
                kind: BasicKind::Object,
                ..
            })
        ));
        let box_int = thread
            .object("java/lang/Integer", "I", &[Value::Int(7)])
            .await?;
        let box_bool = thread
            .object("java/lang/Boolean", "Z", &[Value::Int(1)])
            .await?;
        let box_byte = thread
            .object("java/lang/Byte", "B", &[Value::Int(3)])
            .await?;
        let box_short = thread
            .object("java/lang/Short", "S", &[Value::Int(4)])
            .await?;
        let box_char = thread
            .object("java/lang/Character", "C", &[Value::Int(65)])
            .await?;
        let box_long = thread
            .object("java/lang/Long", "J", &[Value::Long(99)])
            .await?;
        let box_float = thread
            .object("java/lang/Float", "F", &[Value::Float(1.5)])
            .await?;
        let box_double = thread
            .object("java/lang/Double", "D", &[Value::Double(2.5)])
            .await?;
        for boxed in [box_int, box_bool, box_byte, box_short, box_char] {
            assert!(matches!(
                resolve_const_arg(&boxed, true),
                Some(MhVal::Const {
                    kind: BasicKind::Int,
                    ..
                })
            ));
        }
        assert!(matches!(
            resolve_const_arg(&box_long, true),
            Some(MhVal::Const {
                kind: BasicKind::Long,
                ..
            })
        ));
        assert!(matches!(
            resolve_const_arg(&box_float, true),
            Some(MhVal::Const {
                kind: BasicKind::Float,
                ..
            })
        ));
        assert!(matches!(
            resolve_const_arg(&box_double, true),
            Some(MhVal::Const {
                kind: BasicKind::Double,
                ..
            })
        ));
        assert!(matches!(
            resolve_const_arg(&Value::Int(5), false),
            Some(MhVal::Const {
                kind: BasicKind::Int,
                ..
            })
        ));
        assert!(matches!(
            resolve_const_arg(&Value::Long(5), false),
            Some(MhVal::Const {
                kind: BasicKind::Long,
                ..
            })
        ));
        assert!(matches!(
            resolve_const_arg(&Value::Float(5.0), false),
            Some(MhVal::Const {
                kind: BasicKind::Float,
                ..
            })
        ));
        assert!(matches!(
            resolve_const_arg(&Value::Double(5.0), false),
            Some(MhVal::Const {
                kind: BasicKind::Double,
                ..
            })
        ));
        assert!(resolve_const_arg(&Value::Unused, false).is_none());

        assert_eq!(
            narrow_const_return(&Value::Int(3), &FieldType::Base(BaseType::Boolean)),
            Some(Value::Int(1))
        );
        assert_eq!(
            narrow_const_return(&Value::Int(255), &FieldType::Base(BaseType::Byte)),
            Some(Value::Int(-1))
        );
        assert_eq!(
            narrow_const_return(&Value::Int(-1), &FieldType::Base(BaseType::Char)),
            Some(Value::Int(65535))
        );
        assert_eq!(
            narrow_const_return(&Value::Int(65535), &FieldType::Base(BaseType::Short)),
            Some(Value::Int(-1))
        );
        assert_eq!(
            narrow_const_return(&Value::Long(7), &FieldType::Base(BaseType::Long)),
            Some(Value::Long(7))
        );
        assert_eq!(
            narrow_const_return(&Value::Float(1.0), &FieldType::Base(BaseType::Float)),
            Some(Value::Float(1.0))
        );
        assert_eq!(
            narrow_const_return(&Value::Double(2.0), &FieldType::Base(BaseType::Double)),
            Some(Value::Double(2.0))
        );
        assert!(narrow_const_return(&Value::Int(1), &FieldType::Base(BaseType::Long)).is_none());

        // 6. sub_mh_vmentry_matches
        let vmentry = {
            let form = id_mh.as_object_ref()?.value("form")?;
            form.as_object_ref()?.value("vmentry")?
        };
        let (vm_cls, vm_name) = {
            let obj = vmentry.as_object_ref()?;
            (
                mirror_internal_name(&obj.value("clazz")?)?,
                obj.value("name")?.as_string()?,
            )
        };
        assert!(sub_mh_vmentry_matches(&id_mh, &vmentry, &vm_cls, &vm_name));
        assert!(sub_mh_vmentry_matches(
            &id_mh,
            &Value::Object(None),
            &vm_cls,
            &vm_name
        ));
        assert!(!sub_mh_vmentry_matches(
            &id_mh,
            &Value::Object(None),
            &vm_cls,
            "wrongName"
        ));
        assert!(!sub_mh_vmentry_matches(
            &Value::Object(None),
            &vmentry,
            &vm_cls,
            &vm_name
        ));

        // 7. member_type_references_unloadable & method_type_references_unloadable
        assert!(!member_type_references_unloadable(&thread, &Value::Object(None)).await);
        assert!(!member_type_references_unloadable(&thread, &desc_str).await);
        assert!(!member_type_references_unloadable(&thread, &mt_val).await);
        assert!(!member_type_references_unloadable(&thread, &str_mirror).await);
        assert!(!member_type_references_unloadable(&thread, &nested_type).await);
        assert!(!member_type_references_unloadable(&thread, &flat_type).await);
        let obj_val = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        assert!(member_type_references_unloadable(&thread, &obj_val).await);
        assert!(method_type_references_unloadable(&thread, &obj_val).await);

        // 8. form_is_bound_zero_arg_getter & form_is_dynamic_invoker
        let const_mh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "constant(Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[str_mirror.clone(), "hello".to_object(&thread).await?],
            )
            .await?;
        let exact_invoker = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "exactInvoker(Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&mt_val),
            )
            .await?;
        let _ = form_is_bound_zero_arg_getter(&*const_mh.as_object_ref()?);
        let _ = form_is_dynamic_invoker(&*exact_invoker.as_object_ref()?);
        let _ = form_is_bound_zero_arg_getter(&*exact_invoker.as_object_ref()?);
        let _ = form_is_dynamic_invoker(&*const_mh.as_object_ref()?);

        Ok(())
    }

    #[tokio::test]
    async fn mh_emitter_primitives_push_val_and_locals() -> crate::Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let (mut emitter, _params) = MhEmitter::new(&thread, true, true, &[])?;

        for kind in [
            BasicKind::Int,
            BasicKind::Long,
            BasicKind::Float,
            BasicKind::Double,
            BasicKind::Object,
            BasicKind::Void,
        ] {
            for slot in [0u16, 1, 2, 3, 4, 260] {
                emitter.emit_load_local(slot, kind);
                emitter.emit_store_local(slot, kind);
            }
        }

        // push_val across all variants & constant encodings.
        assert!(emitter.push_val(&MhVal::Void, BasicKind::Void).is_some());
        assert!(emitter.push_val(&MhVal::Void, BasicKind::Int).is_none());
        assert!(
            emitter
                .push_val(
                    &MhVal::Local {
                        slot: 1,
                        kind: BasicKind::Int
                    },
                    BasicKind::Long
                )
                .is_none()
        );
        for v in [-1i32, 0, 1, 2, 3, 4, 5, 42, 1000, 100_000] {
            assert!(
                emitter
                    .push_val(
                        &MhVal::Const {
                            value: Value::Int(v),
                            kind: BasicKind::Int
                        },
                        BasicKind::Int
                    )
                    .is_some()
            );
        }
        for v in [0i64, 1, 999_999] {
            assert!(
                emitter
                    .push_val(
                        &MhVal::Const {
                            value: Value::Long(v),
                            kind: BasicKind::Long
                        },
                        BasicKind::Long
                    )
                    .is_some()
            );
        }
        for v in [0.0f32, 1.0, 2.0, 3.5] {
            assert!(
                emitter
                    .push_val(
                        &MhVal::Const {
                            value: Value::Float(v),
                            kind: BasicKind::Float
                        },
                        BasicKind::Float
                    )
                    .is_some()
            );
        }
        for v in [0.0f64, 1.0, 4.5] {
            assert!(
                emitter
                    .push_val(
                        &MhVal::Const {
                            value: Value::Double(v),
                            kind: BasicKind::Double
                        },
                        BasicKind::Double
                    )
                    .is_some()
            );
        }
        assert!(
            emitter
                .push_val(
                    &MhVal::Const {
                        value: Value::Object(None),
                        kind: BasicKind::Object
                    },
                    BasicKind::Object
                )
                .is_some()
        );
        let s1 = "a".to_object(&thread).await?;
        let s2 = "b".to_object(&thread).await?;
        assert!(
            emitter
                .push_val(
                    &MhVal::SelectAlternative {
                        test_local: 0,
                        if_true: s1.clone(),
                        if_false: s2,
                    },
                    BasicKind::Object
                )
                .is_some()
        );
        assert!(
            emitter
                .push_val(
                    &MhVal::SelectAlternative {
                        test_local: 0,
                        if_true: s1.clone(),
                        if_false: s1.clone(),
                    },
                    BasicKind::Int
                )
                .is_none()
        );
        assert!(
            emitter
                .materialize_to_local(
                    &MhVal::Const {
                        value: Value::Int(11),
                        kind: BasicKind::Int
                    },
                    BasicKind::Int
                )
                .is_some()
        );
        assert!(emitter.emit_require_non_null().await.is_some());

        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "lowers tableSwitch, guardWithTest, DelegatingMethodHandle, and DirectMethodHandle combinators"
    )]
    #[tokio::test]
    async fn mh_compile_table_switch_and_combinators() -> crate::Result<()> {
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let object_cls = thread.class("java/lang/Object").await?;
        let int_mirror = thread.class("int").await?.to_object(&thread).await?;
        let bool_mirror = thread.class("boolean").await?.to_object(&thread).await?;
        let int_ft = FieldType::Base(BaseType::Int);

        // Build constant MethodHandles for `(int) -> int` switch cases.
        let make_int_case = |n: i32| {
            let thread = Arc::clone(&thread);
            let int_mirror = int_mirror.clone();
            async move {
                let boxed = thread
                    .object("java/lang/Integer", "I", &[Value::Int(n)])
                    .await?;
                let c = thread
                    .try_invoke(
                        "java/lang/invoke/MethodHandles",
                        "constant(Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                        &[int_mirror.clone(), boxed],
                    )
                    .await?;
                let cls_arr = thread.class("[Ljava/lang/Class;").await?;
                let drop_types = Value::new_object(
                    thread.vm()?.garbage_collector(),
                    Reference::try_from((cls_arr, vec![int_mirror]))?,
                );
                thread
                    .try_invoke(
                        "java/lang/invoke/MethodHandles",
                        "dropArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                        &[c, Value::Int(0), drop_types],
                    )
                    .await
            }
        };

        let def_case = make_int_case(-1).await?;
        let case0 = make_int_case(10).await?;
        let case1 = make_int_case(20).await?;
        let mh_arr_cls = thread.class("[Ljava/lang/invoke/MethodHandle;").await?;
        let cases_arr = Value::new_object(
            gc,
            Reference::try_from((mh_arr_cls, vec![case0.clone(), case1.clone()]))?,
        );

        // Java 17+ MethodHandles.tableSwitch(defaultCase, cases)
        let ts_mh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "tableSwitch(Ljava/lang/invoke/MethodHandle;[Ljava/lang/invoke/MethodHandle;)Ljava/lang/invoke/MethodHandle;",
                &[def_case.clone(), cases_arr],
            )
            .await?;

        // 1. Dynamic selector lowers `tableSwitch` via `try_lower_intrinsic_mh` + `lower_table_switch`.
        let lowered_dyn = lower_method_handle(
            &thread,
            gc,
            &object_cls,
            true,
            &ts_mh,
            "(I)I",
            std::slice::from_ref(&int_ft),
            Some(&int_ft),
        )
        .await?;
        assert!(
            lowered_dyn.is_some(),
            "dynamic tableSwitch handle should lower"
        );

        // 2. Constant-folded selector (in-range and out-of-range -> default).
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
        for sel in [1i32, 99i32] {
            let boxed_sel = thread
                .object("java/lang/Integer", "I", &[Value::Int(sel)])
                .await?;
            let ins_args = Value::new_object(
                gc,
                Reference::try_from((obj_arr_cls.clone(), vec![boxed_sel]))?,
            );
            let folded = thread
                .try_invoke(
                    "java/lang/invoke/MethodHandles",
                    "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                    &[ts_mh.clone(), Value::Int(0), ins_args],
                )
                .await?;
            assert!(
                lower_method_handle(
                    &thread,
                    gc,
                    &object_cls,
                    true,
                    &folded,
                    "()I",
                    &[],
                    Some(&int_ft)
                )
                .await?
                .is_some(),
                "constant-folded tableSwitch({sel}) should lower"
            );
        }

        // 3. guardWithTest exercises `profileBoolean` + `selectAlternative` + DelegatingMethodHandle.
        let test_true = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&bool_mirror),
            )
            .await?;
        let c_true = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "constant(Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[
                    int_mirror.clone(),
                    thread
                        .object("java/lang/Integer", "I", &[Value::Int(100)])
                        .await?,
                ],
            )
            .await?;
        let c_false = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "constant(Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[
                    int_mirror,
                    thread
                        .object("java/lang/Integer", "I", &[Value::Int(200)])
                        .await?,
                ],
            )
            .await?;
        let cls_arr = thread.class("[Ljava/lang/Class;").await?;
        let bool_drop = Value::new_object(gc, Reference::try_from((cls_arr, vec![bool_mirror]))?);
        let t_branch = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "dropArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[c_true, Value::Int(0), bool_drop.clone()],
            )
            .await?;
        let f_branch = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "dropArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[c_false, Value::Int(0), bool_drop],
            )
            .await?;
        let gwt = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "guardWithTest(Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodHandle;)Ljava/lang/invoke/MethodHandle;",
                &[test_true, t_branch, f_branch],
            )
            .await?;
        let bool_ft = FieldType::Base(BaseType::Boolean);
        let lowered_gwt = lower_method_handle(
            &thread,
            gc,
            &object_cls,
            true,
            &gwt,
            "(Z)I",
            std::slice::from_ref(&bool_ft),
            Some(&int_ft),
        )
        .await?;
        assert!(lowered_gwt.is_some(), "guardWithTest handle should lower");

        // 4. DelegatingMethodHandle (`asType` changing `int -> long`) exercises `getTarget`.
        let long_mirror = thread.class("long").await?.to_object(&thread).await?;
        let mt_bool_long = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[
                    long_mirror,
                    thread.class("boolean").await?.to_object(&thread).await?,
                ],
            )
            .await?;
        let adapted = thread
            .try_invoke(
                "java/lang/invoke/MethodHandle",
                "asType(Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[gwt.clone(), mt_bool_long],
            )
            .await?;
        let long_ft = FieldType::Base(BaseType::Long);
        let _ = lower_method_handle(
            &thread,
            gc,
            &object_cls,
            true,
            &adapted,
            "(Z)J",
            std::slice::from_ref(&bool_ft),
            Some(&long_ft),
        )
        .await?;

        // 5. Constant-folded guardWithTest (`selectAlternative` constant true/false branches).
        for flag in [1i32, 0i32] {
            let boxed_b = thread
                .object("java/lang/Boolean", "Z", &[Value::Int(flag)])
                .await?;
            let ins_b = Value::new_object(
                gc,
                Reference::try_from((obj_arr_cls.clone(), vec![boxed_b]))?,
            );
            let folded_gwt = thread
                .try_invoke(
                    "java/lang/invoke/MethodHandles",
                    "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                    &[gwt.clone(), Value::Int(0), ins_b],
                )
                .await?;
            let _ = lower_method_handle(
                &thread,
                gc,
                &object_cls,
                true,
                &folded_gwt,
                "()I",
                &[],
                Some(&int_ft),
            )
            .await?;
        }

        // 6. Field getters/setters (instance & static, primitive & object) + explicitCastArguments
        //    + zero handles + bound Class.isInstance.
        let box_cls = {
            use ristretto_classfile::{Field, FieldAccessFlags};
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("MhFieldBox")?;
            let obj_cls_ref = pool.add_class("java/lang/Object")?;
            let inst_int_name = pool.add_utf8("iv")?;
            let int_desc = pool.add_utf8("I")?;
            let inst_str_name = pool.add_utf8("sv")?;
            let str_desc = pool.add_utf8("Ljava/lang/String;")?;
            let static_int_name = pool.add_utf8("siv")?;
            let static_str_name = pool.add_utf8("ssv")?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: obj_cls_ref,
                    fields: vec![
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: inst_int_name,
                            descriptor_index: int_desc,
                            field_type: FieldType::Base(BaseType::Int),
                            attributes: Vec::new(),
                        },
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: inst_str_name,
                            descriptor_index: str_desc,
                            field_type: FieldType::Object(
                                JavaStr::cow_from_str("java/lang/String").into_owned(),
                            ),
                            attributes: Vec::new(),
                        },
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                            name_index: static_int_name,
                            descriptor_index: int_desc,
                            field_type: FieldType::Base(BaseType::Int),
                            attributes: Vec::new(),
                        },
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                            name_index: static_str_name,
                            descriptor_index: str_desc,
                            field_type: FieldType::Object(
                                JavaStr::cow_from_str("java/lang/String").into_owned(),
                            ),
                            attributes: Vec::new(),
                        },
                    ],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls.clone()))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls.begin_initialization(thread.logical_thread_id())?;
            cls.complete_initialization()?;
            cls
        };

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let box_mirror = box_cls.to_object(&thread).await?;
        let str_mirror = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let obj_mirror = object_cls.to_object(&thread).await?;
        let int_mirror2 = thread.class("int").await?.to_object(&thread).await?;
        let box_ft = FieldType::Object(JavaStr::cow_from_str("MhFieldBox").into_owned());
        let str_ft = FieldType::Object(JavaStr::cow_from_str("java/lang/String").into_owned());
        let obj_ft = FieldType::Object(JavaStr::cow_from_str("java/lang/Object").into_owned());

        let get_sv = thread
            .try_invoke(
                lookup_cls.name(),
                "findGetter(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    box_mirror.clone(),
                    "sv".to_object(&thread).await?,
                    str_mirror.clone(),
                ],
            )
            .await?;
        let set_sv = thread
            .try_invoke(
                lookup_cls.name(),
                "findSetter(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    box_mirror.clone(),
                    "sv".to_object(&thread).await?,
                    str_mirror.clone(),
                ],
            )
            .await?;
        let get_ssv = thread
            .try_invoke(
                lookup_cls.name(),
                "findStaticGetter(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    box_mirror.clone(),
                    "ssv".to_object(&thread).await?,
                    str_mirror.clone(),
                ],
            )
            .await?;
        let set_ssv = thread
            .try_invoke(
                lookup_cls.name(),
                "findStaticSetter(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    box_mirror,
                    "ssv".to_object(&thread).await?,
                    str_mirror.clone(),
                ],
            )
            .await?;

        // Lower setters & getters (including via `asType` with Object arg to trigger `checkCast` / `castReference`).
        let void_mirror = thread.class("void").await?.to_object(&thread).await?;
        let mt_box_obj_void = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;Ljava/lang/Class;[Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[
                    void_mirror.clone(),
                    box_cls.to_object(&thread).await?,
                    Value::new_object(
                        gc,
                        Reference::try_from((
                            thread.class("[Ljava/lang/Class;").await?,
                            vec![obj_mirror.clone()],
                        ))?,
                    ),
                ],
            )
            .await?;
        let set_sv_cast = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "explicitCastArguments(Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[set_sv.clone(), mt_box_obj_void],
            )
            .await?;
        let mt_obj_void = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[void_mirror, obj_mirror.clone()],
            )
            .await?;
        let set_ssv_cast = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "explicitCastArguments(Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[set_ssv.clone(), mt_obj_void],
            )
            .await?;

        assert!(
            lower_method_handle(
                &thread,
                gc,
                &object_cls,
                true,
                &get_sv,
                "(LMhFieldBox;)Ljava/lang/String;",
                std::slice::from_ref(&box_ft),
                Some(&str_ft),
            )
            .await?
            .is_some()
        );
        assert!(
            lower_method_handle(
                &thread,
                gc,
                &object_cls,
                true,
                &set_sv,
                "(LMhFieldBox;Ljava/lang/String;)V",
                &[box_ft.clone(), str_ft.clone()],
                None,
            )
            .await?
            .is_some()
        );
        let _ = lower_method_handle(
            &thread,
            gc,
            &object_cls,
            true,
            &set_sv_cast,
            "(LMhFieldBox;Ljava/lang/Object;)V",
            &[box_ft, obj_ft.clone()],
            None,
        )
        .await?;
        assert!(
            lower_method_handle(
                &thread,
                gc,
                &object_cls,
                true,
                &get_ssv,
                "()Ljava/lang/String;",
                &[],
                Some(&str_ft),
            )
            .await?
            .is_some()
        );
        assert!(
            lower_method_handle(
                &thread,
                gc,
                &object_cls,
                true,
                &set_ssv,
                "(Ljava/lang/String;)V",
                std::slice::from_ref(&str_ft),
                None,
            )
            .await?
            .is_some()
        );
        let _ = lower_method_handle(
            &thread,
            gc,
            &object_cls,
            true,
            &set_ssv_cast,
            "(Ljava/lang/Object;)V",
            std::slice::from_ref(&obj_ft),
            None,
        )
        .await?;

        // Zero handles across primitive & reference types.
        for (mirror, desc, ret) in [
            (int_mirror2, "()I", Some(int_ft)),
            (
                thread.class("float").await?.to_object(&thread).await?,
                "()F",
                Some(FieldType::Base(BaseType::Float)),
            ),
            (
                thread.class("double").await?.to_object(&thread).await?,
                "()D",
                Some(FieldType::Base(BaseType::Double)),
            ),
            (str_mirror.clone(), "()Ljava/lang/String;", Some(str_ft)),
        ] {
            let z = thread
                .try_invoke(
                    "java/lang/invoke/MethodHandles",
                    "zero(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                    &[mirror],
                )
                .await?;
            let _ =
                lower_method_handle(&thread, gc, &object_cls, true, &z, desc, &[], ret.as_ref())
                    .await?;
        }

        // Bound Class.isInstance(Object) -> exercises `lower_const_class_is_instance`.
        let cls_mirror = thread
            .class("java/lang/Class")
            .await?
            .to_object(&thread)
            .await?;
        let mt_obj_bool = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[
                    thread.class("boolean").await?.to_object(&thread).await?,
                    obj_mirror,
                ],
            )
            .await?;
        let is_inst_mh = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup,
                    cls_mirror,
                    "isInstance".to_object(&thread).await?,
                    mt_obj_bool,
                ],
            )
            .await?;
        let bound_is_inst = thread
            .try_invoke(
                "java/lang/invoke/MethodHandle",
                "bindTo(Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[is_inst_mh, str_mirror],
            )
            .await?;
        let _ = lower_method_handle(
            &thread,
            gc,
            &object_cls,
            true,
            &bound_is_inst,
            "(Ljava/lang/Object;)Z",
            std::slice::from_ref(&obj_ft),
            Some(&bool_ft),
        )
        .await?;

        // Cover BasicKind::zero_value across all variants.
        assert_eq!(BasicKind::Int.zero_value(), Value::Int(0));
        assert_eq!(BasicKind::Long.zero_value(), Value::Long(0));
        assert_eq!(BasicKind::Float.zero_value(), Value::Float(0.0));
        assert_eq!(BasicKind::Double.zero_value(), Value::Double(0.0));
        assert_eq!(BasicKind::Object.zero_value(), Value::Object(None));
        assert_eq!(BasicKind::Void.zero_value(), Value::Object(None));

        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        clippy::similar_names,
        reason = "exercises MhEmitter LambdaForm DMH/Delegating/TableSwitch/IsInstance/TopCtor/DynamicInvoker paths"
    )]
    #[tokio::test]
    async fn mh_compile_lambda_form_dmh_table_switch_is_instance_and_top_ctors() -> crate::Result<()>
    {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let object_cls = thread.class("java/lang/Object").await?;
        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let str_cls = thread.class("java/lang/String").await?;
        let str_mirror = str_cls.to_object(&thread).await?;
        let obj_mirror = object_cls.to_object(&thread).await?;
        let int_mirror = thread.class("int").await?.to_object(&thread).await?;
        let bool_mirror = thread.class("boolean").await?.to_object(&thread).await?;
        let void_mirror = thread.class("void").await?.to_object(&thread).await?;
        let cs_mirror = thread
            .class("java/lang/CharSequence")
            .await?
            .to_object(&thread)
            .await?;
        let obj_ft = FieldType::Object(JavaStr::cow_from_str("java/lang/Object").into_owned());
        let str_ft = FieldType::Object(JavaStr::cow_from_str("java/lang/String").into_owned());
        let int_ft = FieldType::Base(BaseType::Int);
        let bool_ft = FieldType::Base(BaseType::Boolean);

        // Helper to invoke `MethodType.methodType(Class, Class[])`.
        let cls_arr_cls = thread.class("[Ljava/lang/Class;").await?;
        let make_mt = |ret: Value, params: Vec<Value>| {
            let thread = thread.clone();
            let cls_arr_cls = cls_arr_cls.clone();
            async move {
                let arr = Value::new_object(
                    gc,
                    ristretto_classloader::Reference::try_from((cls_arr_cls, params))?,
                );
                thread
                    .try_invoke(
                        "java/lang/invoke/MethodType",
                        "methodType(Ljava/lang/Class;[Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                        &[ret, arr],
                    )
                    .await
            }
        };

        // 1. Direct `MhEmitter::lower_lambda_form` on real JDK DirectMethodHandles (static,
        //    virtual, interface, field getter/setter, static getter/setter) AND DelegatingMH!
        let mt_i_str = make_mt(str_mirror.clone(), vec![int_mirror.clone()]).await?;
        let dmh_static = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    str_mirror.clone(),
                    "valueOf".to_object(&thread).await?,
                    mt_i_str,
                ],
            )
            .await?;
        let mt_len = make_mt(int_mirror.clone(), Vec::new()).await?;
        let dmh_virtual = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    str_mirror.clone(),
                    "length".to_object(&thread).await?,
                    mt_len.clone(),
                ],
            )
            .await?;
        let dmh_iface = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    cs_mirror.clone(),
                    "length".to_object(&thread).await?,
                    mt_len,
                ],
            )
            .await?;

        // Field getter/setter DMHs on a synthetic box class
        let box_cls = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("MhLfFieldBox")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let obj_init = pool.add_method_ref(super_cls, "<init>", "()V")?;
            let f_s = pool.add_utf8("s")?;
            let f_ss = pool.add_utf8("ss")?;
            let d_str = pool.add_utf8("Ljava/lang/String;")?;
            let d_cs = pool.add_utf8("Ljava/lang/CharSequence;")?;
            let init_idx = pool.add_utf8("<init>")?;
            let init_desc = pool.add_utf8("(Ljava/lang/CharSequence;)V")?;
            let code_idx = pool.add_utf8("Code")?;
            let init_m = CfMethod {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: init_idx,
                descriptor_index: init_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_idx,
                    max_stack: 2,
                    max_locals: 2,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokespecial(obj_init),
                        Instruction::Return,
                    ],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            };
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    fields: vec![
                        ristretto_classfile::Field {
                            access_flags: ristretto_classfile::FieldAccessFlags::PUBLIC,
                            name_index: f_s,
                            descriptor_index: d_str,
                            field_type: str_ft.clone(),
                            attributes: Vec::new(),
                        },
                        ristretto_classfile::Field {
                            access_flags: ristretto_classfile::FieldAccessFlags::PUBLIC
                                | ristretto_classfile::FieldAccessFlags::STATIC,
                            name_index: f_ss,
                            descriptor_index: d_cs,
                            field_type: FieldType::Object(
                                JavaStr::cow_from_str("java/lang/CharSequence").into_owned(),
                            ),
                            attributes: Vec::new(),
                        },
                    ],
                    methods: vec![init_m],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls.clone()))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };
        let box_mirror = box_cls.to_object(&thread).await?;
        let box_ft = FieldType::Object(JavaStr::cow_from_str("MhLfFieldBox").into_owned());
        let dmh_getter = thread
            .try_invoke(
                lookup_cls.name(),
                "findGetter(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    box_mirror.clone(),
                    "s".to_object(&thread).await?,
                    str_mirror.clone(),
                ],
            )
            .await?;
        let dmh_setter = thread
            .try_invoke(
                lookup_cls.name(),
                "findSetter(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    box_mirror.clone(),
                    "s".to_object(&thread).await?,
                    str_mirror.clone(),
                ],
            )
            .await?;
        let dmh_sgetter = thread
            .try_invoke(
                lookup_cls.name(),
                "findStaticGetter(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    box_mirror.clone(),
                    "ss".to_object(&thread).await?,
                    cs_mirror.clone(),
                ],
            )
            .await?;
        let dmh_ssetter = thread
            .try_invoke(
                lookup_cls.name(),
                "findStaticSetter(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    box_mirror.clone(),
                    "ss".to_object(&thread).await?,
                    cs_mirror.clone(),
                ],
            )
            .await?;

        // Force lowering via `lower_lambda_form` directly so Case B (`linkToStatic`/`linkToVirtual`/
        // `linkToInterface`) and Case C (`internalMemberName`/`internalMemberNameEnsureInit`/
        // `ensureInitialized`/`checkBase`/`checkCast`) execute!
        let lf_cases: Vec<(Value, Vec<FieldType>, BasicKind)> = vec![
            (dmh_static.clone(), vec![int_ft.clone()], BasicKind::Object),
            (dmh_virtual.clone(), vec![str_ft.clone()], BasicKind::Int),
            (dmh_iface, vec![obj_ft.clone()], BasicKind::Int),
            (dmh_getter, vec![box_ft.clone()], BasicKind::Object),
            (
                dmh_setter,
                vec![box_ft.clone(), str_ft.clone()],
                BasicKind::Void,
            ),
            (dmh_sgetter, Vec::new(), BasicKind::Object),
            (dmh_ssetter, vec![obj_ft.clone()], BasicKind::Void),
        ];
        for (mh, ptypes, ret_kind) in lf_cases {
            let form = mh.as_object_ref()?.value("form")?;
            let (mut em, pvals) = MhEmitter::new(&thread, true, true, &ptypes)?;
            let _ = em
                .lower_lambda_form(mh, form, &pvals, ret_kind, 0, false)
                .await?;
        }

        // Also lower `DelegatingMethodHandle` (`asVarargsCollector`), `identity`, `zero` via
        // `lower_lambda_form`!
        let obj_arr_mirror = thread
            .class("[Ljava/lang/Object;")
            .await?
            .to_object(&thread)
            .await?;
        let mt_arr_str = make_mt(str_mirror.clone(), vec![obj_arr_mirror.clone()]).await?;
        let arr_cls_mirror = thread
            .class("java/util/Arrays")
            .await?
            .to_object(&thread)
            .await?;
        let arrays_to_str = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    arr_cls_mirror,
                    "toString".to_object(&thread).await?,
                    mt_arr_str,
                ],
            )
            .await?;
        let varargs_mh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandle",
                "asVarargsCollector(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[arrays_to_str, obj_arr_mirror],
            )
            .await?;
        let varargs_form = varargs_mh.as_object_ref()?.value("form")?;
        let (mut em, pvals) = MhEmitter::new(&thread, true, true, std::slice::from_ref(&obj_ft))?;
        let _ = em
            .lower_lambda_form(
                varargs_mh,
                varargs_form,
                &pvals,
                BasicKind::Object,
                0,
                false,
            )
            .await?;

        let id_int = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&int_mirror),
            )
            .await?;
        let id_form = id_int.as_object_ref()?.value("form")?;
        let (mut em, pvals) = MhEmitter::new(&thread, true, true, std::slice::from_ref(&int_ft))?;
        let _ = em
            .lower_lambda_form(id_int, id_form, &pvals, BasicKind::Int, 0, false)
            .await?;

        // 2. `lower_const_class_is_instance`: primitive class (`int.class`) and const null object!
        let cls_mirror = thread
            .class("java/lang/Class")
            .await?
            .to_object(&thread)
            .await?;
        let mt_obj_bool = make_mt(bool_mirror, vec![obj_mirror.clone()]).await?;
        let is_inst_mh = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    cls_mirror,
                    "isInstance".to_object(&thread).await?,
                    mt_obj_bool,
                ],
            )
            .await?;
        let bound_prim_is_inst = thread
            .try_invoke(
                "java/lang/invoke/MethodHandle",
                "bindTo(Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[is_inst_mh.clone(), int_mirror.clone()],
            )
            .await?;
        let _ = lower_method_handle(
            &thread,
            gc,
            &object_cls,
            true,
            &bound_prim_is_inst,
            "(Ljava/lang/Object;)Z",
            std::slice::from_ref(&obj_ft),
            Some(&bool_ft),
        )
        .await?;
        let bound_str_is_inst = thread
            .try_invoke(
                "java/lang/invoke/MethodHandle",
                "bindTo(Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[is_inst_mh, str_mirror.clone()],
            )
            .await?;
        let null_arg_arr = Value::new_object(
            gc,
            ristretto_classloader::Reference::try_from((
                thread.class("[Ljava/lang/Object;").await?,
                vec![Value::Object(None)],
            ))?,
        );
        let bound_null_is_inst = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[bound_str_is_inst, Value::Int(0), null_arg_arr],
            )
            .await?;
        let _ = lower_method_handle(
            &thread,
            gc,
            &object_cls,
            true,
            &bound_null_is_inst,
            "()Z",
            &[],
            Some(&bool_ft),
        )
        .await?;

        // 3. `tableSwitch` with bound constant selector (`lower_table_switch` constant-fold path)
        let mh_arr_cls = thread.class("[Ljava/lang/invoke/MethodHandle;").await?;
        let c0 = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "constant(Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[int_mirror.clone(), 10i32.to_object(&thread).await?],
            )
            .await?;
        let c1 = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "constant(Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[int_mirror.clone(), 20i32.to_object(&thread).await?],
            )
            .await?;
        let int_arr_cls = Value::new_object(
            gc,
            ristretto_classloader::Reference::try_from((
                cls_arr_cls.clone(),
                vec![int_mirror.clone()],
            ))?,
        );
        let drop_c0 = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "dropArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[c0, Value::Int(0), int_arr_cls.clone()],
            )
            .await?;
        let drop_c1 = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "dropArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[c1, Value::Int(0), int_arr_cls],
            )
            .await?;
        let cases_arr = Value::new_object(
            gc,
            ristretto_classloader::Reference::try_from((
                mh_arr_cls,
                vec![drop_c0.clone(), drop_c1],
            ))?,
        );
        let ts_mh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "tableSwitch(Ljava/lang/invoke/MethodHandle;[Ljava/lang/invoke/MethodHandle;)Ljava/lang/invoke/MethodHandle;",
                &[drop_c0, cases_arr],
            )
            .await?;
        // Lower both dynamic and constant-bound selector (`0` and `-1` default).
        let _ = lower_method_handle(
            &thread,
            gc,
            &object_cls,
            true,
            &ts_mh,
            "(I)I",
            std::slice::from_ref(&int_ft),
            Some(&int_ft),
        )
        .await?;
        for sel in [0i32, -1i32] {
            let sel_arr = Value::new_object(
                gc,
                ristretto_classloader::Reference::try_from((
                    thread.class("[Ljava/lang/Object;").await?,
                    vec![sel.to_object(&thread).await?],
                ))?,
            );
            let ts_const = thread
                .try_invoke(
                    "java/lang/invoke/MethodHandles",
                    "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                    &[ts_mh.clone(), Value::Int(0), sel_arr],
                )
                .await?;
            let _ = lower_method_handle(
                &thread,
                gc,
                &object_cls,
                true,
                &ts_const,
                "()I",
                &[],
                Some(&int_ft),
            )
            .await?;
        }

        // 4. `try_lower_top_constructor`: subtype param (`String` -> `CharSequence`), void reject,
        //    WeakReference (`reference_kind.is_some()`) reject!
        let box_ctor_mt = make_mt(void_mirror.clone(), vec![cs_mirror]).await?;
        let box_ctor_mh = thread
            .try_invoke(
                lookup_cls.name(),
                "findConstructor(Ljava/lang/Class;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup.clone(), box_mirror, box_ctor_mt],
            )
            .await?;
        let lowered_ctor = try_lower_top_constructor(
            &thread,
            gc,
            &object_cls,
            &box_ctor_mh,
            std::slice::from_ref(&str_ft),
            Some(&box_ft),
        )
        .await?;
        assert!(matches!(lowered_ctor, Some(LoweredMh::Constructor { .. })));
        assert!(
            try_lower_top_constructor(
                &thread,
                gc,
                &object_cls,
                &box_ctor_mh,
                std::slice::from_ref(&str_ft),
                None,
            )
            .await?
            .is_none()
        );
        let weak_ref_mirror = thread
            .class("java/lang/ref/WeakReference")
            .await?
            .to_object(&thread)
            .await?;
        let wr_mt = make_mt(void_mirror, vec![obj_mirror]).await?;
        let wr_ctor = thread
            .try_invoke(
                lookup_cls.name(),
                "findConstructor(Ljava/lang/Class;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup, weak_ref_mirror, wr_mt],
            )
            .await?;
        let wr_ft =
            FieldType::Object(JavaStr::cow_from_str("java/lang/ref/WeakReference").into_owned());
        assert!(
            try_lower_top_constructor(
                &thread,
                gc,
                &object_cls,
                &wr_ctor,
                std::slice::from_ref(&obj_ft),
                Some(&wr_ft),
            )
            .await?
            .is_none()
        );

        // 5. `try_extract_dynamic_invoker_call_site`, `form_is_dynamic_invoker`,
        //    `form_is_bound_zero_arg_getter`, and `resolve_member_descriptor_fast`!
        for cs_cls_name in [
            "java/lang/invoke/MutableCallSite",
            "java/lang/invoke/VolatileCallSite",
            "java/lang/invoke/ConstantCallSite",
        ] {
            let cs = thread
                .object(
                    cs_cls_name,
                    "Ljava/lang/invoke/MethodHandle;",
                    std::slice::from_ref(&dmh_static),
                )
                .await?;
            let dyn_inv = thread
                .try_invoke(
                    "java/lang/invoke/CallSite",
                    "dynamicInvoker()Ljava/lang/invoke/MethodHandle;",
                    std::slice::from_ref(&cs),
                )
                .await?;
            let extracted = try_extract_dynamic_invoker_call_site(&dyn_inv);
            if cs_cls_name != "java/lang/invoke/ConstantCallSite" {
                assert!(extracted.is_some());
            }
            if let Ok(view) = dyn_inv.as_object_ref() {
                let _ = form_is_dynamic_invoker(&view);
                let _ = form_is_bound_zero_arg_getter(&view);
            }
        }
        // Uncached MethodType descriptor path in `resolve_member_descriptor_fast`.
        let dmh_member = dmh_virtual.as_object_ref()?.value("member")?;
        let mt_uncached = dmh_member.as_object_ref()?.value("type")?;
        if let Ok(mut mt_obj) = mt_uncached.as_object_mut()
            && mt_obj.class().name() == "java/lang/invoke/MethodType"
        {
            let _ = mt_obj.set_value("methodDescriptor", Value::Object(None));
        }
        let desc = resolve_member_descriptor_fast(&thread, Some(mt_uncached), None, false).await;
        assert!(desc.is_some());

        // 6. `guardWithTest` (both dynamic bool test -> `lower_select_alternative_invoke` for
        //    int & void return, AND constant-bound true/false test -> constant-folded `selectAlternative`)
        //    + `explicitCastArguments` (`MethodHandleImpl.castReference` / `lower_const_class_cast`)!
        let true_const = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "constant(Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[int_mirror.clone(), 11i32.to_object(&thread).await?],
            )
            .await?;
        let false_const = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "constant(Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[int_mirror.clone(), 22i32.to_object(&thread).await?],
            )
            .await?;
        let bool_mirror2 = thread.class("boolean").await?.to_object(&thread).await?;
        let bool_arr = Value::new_object(
            gc,
            ristretto_classloader::Reference::try_from((
                cls_arr_cls.clone(),
                vec![bool_mirror2.clone()],
            ))?,
        );
        let t_drop = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "dropArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[true_const, Value::Int(0), bool_arr.clone()],
            )
            .await?;
        let f_drop = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "dropArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[false_const, Value::Int(0), bool_arr],
            )
            .await?;
        let id_bool = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&bool_mirror2),
            )
            .await?;
        let gwt = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "guardWithTest(Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodHandle;)Ljava/lang/invoke/MethodHandle;",
                &[id_bool, t_drop, f_drop],
            )
            .await?;
        // Dynamic selector -> lowers `selectAlternative` branch bytecode!
        let _ = lower_method_handle(
            &thread,
            gc,
            &object_cls,
            true,
            &gwt,
            "(Z)I",
            std::slice::from_ref(&bool_ft),
            Some(&int_ft),
        )
        .await?;
        // Constant true & false selectors -> constant-folds `selectAlternative`!
        for flag in [true, false] {
            let arg_arr = Value::new_object(
                gc,
                ristretto_classloader::Reference::try_from((
                    thread.class("[Ljava/lang/Object;").await?,
                    vec![flag.to_object(&thread).await?],
                ))?,
            );
            let gwt_const = thread
                .try_invoke(
                    "java/lang/invoke/MethodHandles",
                    "insertArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                    &[gwt.clone(), Value::Int(0), arg_arr],
                )
                .await?;
            let _ = lower_method_handle(
                &thread,
                gc,
                &object_cls,
                true,
                &gwt_const,
                "()I",
                &[],
                Some(&int_ft),
            )
            .await?;
        }
        // `explicitCastArguments` (`Object` -> `String` -> `length()I`) hits `castReference`!
        let mt_obj_i = make_mt(int_mirror, vec![object_cls.to_object(&thread).await?]).await?;
        let cast_len = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "explicitCastArguments(Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[dmh_virtual, mt_obj_i],
            )
            .await?;
        let _ = lower_method_handle(
            &thread,
            gc,
            &object_cls,
            true,
            &cast_len,
            "(Ljava/lang/Object;)I",
            std::slice::from_ref(&obj_ft),
            Some(&int_ft),
        )
        .await?;

        Ok(())
    }
}
