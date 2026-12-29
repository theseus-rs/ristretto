//! Symbolic bytecode assembler with automatic branch/switch offset resolution, exception table
//! construction, line numbers, local variable ranges, and `max_stack`/`max_locals` computation.

use crate::codegen::cp::ConstantPoolBuilder;
use crate::error::{Error, Result};
use crate::options::DebugInfo;
use crate::types::Type;
use indexmap::IndexMap;
use ristretto_classfile::Method;
use ristretto_classfile::attributes::{
    Attribute, ExceptionTableEntry, Instruction, LineNumber, LocalVariableTable,
    LocalVariableTarget, LookupSwitch, MaxLocals, MaxStack, TableSwitch, TargetType,
    TypeAnnotation,
};

/// Symbolic branch target label within a method's bytecode stream.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Label(pub u32);

/// Conditional or unconditional branch opcode pending label resolution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BranchKind {
    Goto,
    Ifeq,
    Ifne,
    Iflt,
    Ifge,
    Ifgt,
    Ifle,
    IfIcmpeq,
    IfIcmpne,
    IfIcmplt,
    IfIcmpge,
    IfIcmpgt,
    IfIcmple,
    IfAcmpeq,
    IfAcmpne,
    Ifnull,
    Ifnonnull,
}

impl BranchKind {
    fn inverted(self) -> Self {
        match self {
            Self::Goto => Self::Goto,
            Self::Ifeq => Self::Ifne,
            Self::Ifne => Self::Ifeq,
            Self::Iflt => Self::Ifge,
            Self::Ifge => Self::Iflt,
            Self::Ifgt => Self::Ifle,
            Self::Ifle => Self::Ifgt,
            Self::IfIcmpeq => Self::IfIcmpne,
            Self::IfIcmpne => Self::IfIcmpeq,
            Self::IfIcmplt => Self::IfIcmpge,
            Self::IfIcmpge => Self::IfIcmplt,
            Self::IfIcmpgt => Self::IfIcmple,
            Self::IfIcmple => Self::IfIcmpgt,
            Self::IfAcmpeq => Self::IfAcmpne,
            Self::IfAcmpne => Self::IfAcmpeq,
            Self::Ifnull => Self::Ifnonnull,
            Self::Ifnonnull => Self::Ifnull,
        }
    }

    fn instantiate(self, offset: i16) -> Instruction {
        match self {
            Self::Goto => Instruction::Goto(offset),
            Self::Ifeq => Instruction::Ifeq(offset),
            Self::Ifne => Instruction::Ifne(offset),
            Self::Iflt => Instruction::Iflt(offset),
            Self::Ifge => Instruction::Ifge(offset),
            Self::Ifgt => Instruction::Ifgt(offset),
            Self::Ifle => Instruction::Ifle(offset),
            Self::IfIcmpeq => Instruction::If_icmpeq(offset),
            Self::IfIcmpne => Instruction::If_icmpne(offset),
            Self::IfIcmplt => Instruction::If_icmplt(offset),
            Self::IfIcmpge => Instruction::If_icmpge(offset),
            Self::IfIcmpgt => Instruction::If_icmpgt(offset),
            Self::IfIcmple => Instruction::If_icmple(offset),
            Self::IfAcmpeq => Instruction::If_acmpeq(offset),
            Self::IfAcmpne => Instruction::If_acmpne(offset),
            Self::Ifnull => Instruction::Ifnull(offset),
            Self::Ifnonnull => Instruction::Ifnonnull(offset),
        }
    }
}

#[derive(Debug)]
enum PendingItem {
    Instr(Instruction),
    Branch(BranchKind, Label),
    TableSwitch {
        default: Label,
        low: i32,
        high: i32,
        targets: Vec<Label>,
    },
    LookupSwitch {
        default: Label,
        pairs: Vec<(i32, Label)>,
    },
    Bind(Label),
    /// Zero-byte tombstone left by pre-layout peephole/CFG optimization to preserve
    /// `self.items` indices for `line_markers` and `label_item_idx`.
    Removed,
}

#[derive(Debug)]
struct PendingException {
    start: Label,
    end: Label,
    handler: Label,
    catch_type: u16,
    annotations: Option<Box<CodeTypeAnnotations>>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct CodeTypeAnnotations {
    pub visible: Vec<TypeAnnotation>,
    pub invisible: Vec<TypeAnnotation>,
}

impl CodeTypeAnnotations {
    pub fn is_empty(&self) -> bool {
        self.visible.is_empty() && self.invisible.is_empty()
    }

    fn append_at(&mut self, mut annotations: Self, target: &TargetType) {
        for annotation in annotations
            .visible
            .iter_mut()
            .chain(&mut annotations.invisible)
        {
            annotation.target_type.clone_from(target);
        }
        self.visible.append(&mut annotations.visible);
        self.invisible.append(&mut annotations.invisible);
    }
}

#[derive(Debug)]
enum AnnotationSite {
    Instruction { tag: u8, argument: Option<u8> },
    Local { tag: u8, slot: u16, end: Label },
}

#[derive(Debug)]
struct PendingLocalVar {
    start: Label,
    end: Label,
    name: String,
    descriptor: String,
    slot: u16,
}

/// Method bytecode builder converting high-level symbolic emissions into a verified `Attribute::Code`.
#[derive(Debug, Default)]
pub struct CodeBuilder {
    items: Vec<PendingItem>,
    next_label: u32,
    exceptions: Vec<PendingException>,
    line_markers: Vec<(usize, u16)>,
    last_line: Option<u16>,
    local_vars: Vec<PendingLocalVar>,
    // PendingItem indices survive optimization and branch widening, unlike byte offsets.
    type_annotations: Vec<(usize, AnnotationSite, CodeTypeAnnotations)>,
    /// Slots referenced by the descriptor or local annotations even if no
    /// bytecode instruction loads or stores the corresponding local.
    minimum_slots: u16,
    /// Next available local variable slot index.
    next_slot: u16,
    /// High-water mark of local slots allocated.
    peak_slots: u16,
    /// Whether local slot allocation overflowed the JVM 65,535-slot limit.
    locals_overflow: bool,
}

/// Operand categories are sufficient for spilling. The JVM tracks the precise
/// reference type through astore/aload, including uninitialized objects.
fn pushed_type(ins: &Instruction, cp: &ConstantPoolBuilder) -> Result<Type> {
    use crate::ast::PrimitiveKind::{Double, Float, Int, Long};
    use Instruction as I;
    use ristretto_classfile::Constant;
    let pool = cp.pool();
    let constant = |idx| -> Result<Type> {
        Ok(match pool.try_get(idx)? {
            Constant::Integer(_) => Type::Primitive(Int),
            Constant::Float(_) => Type::Primitive(Float),
            Constant::Long(_) => Type::Primitive(Long),
            Constant::Double(_) => Type::Primitive(Double),
            _ => Type::object(),
        })
    };
    Ok(match ins {
        I::Ldc(idx) => constant(u16::from(*idx))?,
        I::Ldc_w(idx) | I::Ldc2_w(idx) => constant(*idx)?,
        I::Getfield(idx)
        | I::Getstatic(idx)
        | I::Invokevirtual(idx)
        | I::Invokespecial(idx)
        | I::Invokestatic(idx)
        | I::Invokeinterface(idx, _)
        | I::Invokedynamic(idx) => {
            let nt = match pool.try_get(*idx)? {
                Constant::MethodRef {
                    name_and_type_index,
                    ..
                }
                | Constant::InterfaceMethodRef {
                    name_and_type_index,
                    ..
                }
                | Constant::FieldRef {
                    name_and_type_index,
                    ..
                }
                | Constant::InvokeDynamic {
                    name_and_type_index,
                    ..
                } => *name_and_type_index,
                _ => return Err(Error::Internal("missing reference descriptor".into())),
            };
            let (_, desc) = pool.try_get_name_and_type(nt)?;
            let bytes = pool.try_get_utf8(*desc)?.as_bytes();
            match bytes.rsplit(|b| *b == b')').next().and_then(|d| d.first()) {
                Some(b'J') => Type::Primitive(Long),
                Some(b'D') => Type::Primitive(Double),
                Some(b'F') => Type::Primitive(Float),
                Some(b'L' | b'[') => Type::object(),
                _ => Type::Primitive(Int),
            }
        }
        other => operand_kind(other),
    })
}

fn operand_kind(ins: &Instruction) -> Type {
    use crate::ast::PrimitiveKind::{Double, Float, Int, Long};
    use Instruction as I;
    match ins {
        I::Aload(_)
        | I::Aload_w(_)
        | I::Aload_0
        | I::Aload_1
        | I::Aload_2
        | I::Aload_3
        | I::Aconst_null
        | I::New(_)
        | I::Newarray(_)
        | I::Anewarray(_)
        | I::Multianewarray(..)
        | I::Checkcast(_)
        | I::Aaload => Type::object(),
        I::Lload(_)
        | I::Lload_w(_)
        | I::Lload_0
        | I::Lload_1
        | I::Lload_2
        | I::Lload_3
        | I::Lconst_0
        | I::Lconst_1
        | I::Laload
        | I::Ladd
        | I::Lsub
        | I::Lmul
        | I::Ldiv
        | I::Lrem
        | I::Lneg
        | I::Land
        | I::Lor
        | I::Lxor
        | I::Lshl
        | I::Lshr
        | I::Lushr
        | I::I2l
        | I::D2l
        | I::F2l => Type::Primitive(Long),
        I::Dload(_)
        | I::Dload_w(_)
        | I::Dload_0
        | I::Dload_1
        | I::Dload_2
        | I::Dload_3
        | I::Dconst_0
        | I::Dconst_1
        | I::Daload
        | I::Dadd
        | I::Dsub
        | I::Dmul
        | I::Ddiv
        | I::Drem
        | I::Dneg
        | I::I2d
        | I::L2d
        | I::F2d => Type::Primitive(Double),
        I::Fload(_)
        | I::Fload_w(_)
        | I::Fload_0
        | I::Fload_1
        | I::Fload_2
        | I::Fload_3
        | I::Fconst_0
        | I::Fconst_1
        | I::Fconst_2
        | I::Faload
        | I::Fadd
        | I::Fsub
        | I::Fmul
        | I::Fdiv
        | I::Frem
        | I::Fneg
        | I::I2f
        | I::D2f
        | I::L2f => Type::Primitive(Float),
        _ => Type::Primitive(Int),
    }
}

impl CodeBuilder {
    /// Recover the live stack at a switch containing handlers. Every incoming
    /// edge has the same slot categories, so one forward edge per label suffices.
    pub(super) fn spill_operands(&mut self, cp: &ConstantPoolBuilder) -> Result<Vec<(u16, Type)>> {
        use Instruction as I;
        let mut stack: Vec<Type> = Vec::new();
        let mut incoming = ahash::AHashMap::new();
        let mut reachable = true;
        for e in &self.exceptions {
            incoming.insert(e.handler, vec![Type::object()]);
        }
        for item in &self.items {
            if !reachable {
                if let PendingItem::Bind(l) = item
                    && let Some(values) = incoming.remove(l)
                {
                    stack = values;
                    reachable = true;
                }
                continue;
            }
            match item {
                PendingItem::Removed => {}
                PendingItem::Bind(l) => {
                    if let Some(values) = incoming.remove(l) {
                        stack = values;
                    }
                }
                PendingItem::Branch(kind, l) => {
                    let (pop, _) = kind.instantiate(0).stack_effect(cp.pool())?;
                    stack.truncate(stack.len().saturating_sub(usize::from(pop)));
                    incoming.insert(*l, stack.clone());
                    if *kind == BranchKind::Goto {
                        stack.clear();
                        reachable = false;
                    }
                }
                PendingItem::TableSwitch {
                    targets, default, ..
                } => {
                    stack.pop();
                    for l in targets.iter().chain([default]) {
                        incoming.insert(*l, stack.clone());
                    }
                    stack.clear();
                    reachable = false;
                }
                PendingItem::LookupSwitch { pairs, default } => {
                    stack.pop();
                    for l in pairs.iter().map(|(_, l)| l).chain([default]) {
                        incoming.insert(*l, stack.clone());
                    }
                    stack.clear();
                    reachable = false;
                }
                PendingItem::Instr(ins) => {
                    if matches!(
                        ins,
                        I::Athrow
                            | I::Return
                            | I::Ireturn
                            | I::Lreturn
                            | I::Freturn
                            | I::Dreturn
                            | I::Areturn
                    ) {
                        stack.clear();
                        reachable = false;
                        continue;
                    }
                    let (pop, push) = ins.stack_effect(cp.pool())?;
                    let base = stack.len().saturating_sub(usize::from(pop));
                    if matches!(
                        ins,
                        I::Dup | I::Dup_x1 | I::Dup_x2 | I::Dup2 | I::Dup2_x1 | I::Dup2_x2
                    ) {
                        let copied = usize::from(push - pop);
                        let top = stack.len().saturating_sub(copied);
                        let vals = stack.get(top..).unwrap_or_default().to_vec();
                        stack.splice(base..base, vals);
                    } else if matches!(ins, I::Swap) {
                        if let Some(slice) = stack.get_mut(base..) {
                            slice.reverse();
                        }
                    } else {
                        stack.truncate(base);
                        if push > 0 {
                            let ty = pushed_type(ins, cp)?;
                            stack.resize(base + usize::from(push), ty);
                        }
                    }
                }
            }
        }
        let mut saved = Vec::new();
        while let Some(ty) = stack.pop() {
            if ty.slot_size() == 2 {
                stack.pop();
            }
            let slot = self.alloc_local(ty.slot_size());
            self.emit_store(&ty, slot);
            saved.push((slot, ty));
        }
        Ok(saved)
    }
}

impl CodeBuilder {
    /// Create a new [`CodeBuilder`] with `initial_slots` already occupied (e.g., `this` + params).
    #[must_use]
    pub const fn new(initial_slots: u16) -> Self {
        Self {
            items: Vec::new(),
            next_label: 0,
            exceptions: Vec::new(),
            line_markers: Vec::new(),
            last_line: None,
            local_vars: Vec::new(),
            type_annotations: Vec::new(),
            minimum_slots: initial_slots,
            next_slot: initial_slots,
            peak_slots: initial_slots,
            locals_overflow: false,
        }
    }

    /// Allocate a fresh unbound [`Label`].
    pub fn new_label(&mut self) -> Label {
        let id = self.next_label;
        self.next_label = self.next_label.saturating_add(1);
        Label(id)
    }

    /// Bind `label` to the current position in the bytecode stream.
    pub fn bind(&mut self, label: Label) {
        self.items.push(PendingItem::Bind(label));
    }

    /// Allocate `slots` (`1` or `2`) for a new local variable and return its starting slot index.
    pub fn alloc_local(&mut self, slots: u16) -> u16 {
        let slot = self.next_slot;
        if let Some(end) = self.next_slot.checked_add(slots) {
            self.next_slot = end;
            self.peak_slots = self.peak_slots.max(end);
        } else {
            self.locals_overflow = true;
            self.next_slot = u16::MAX;
            self.peak_slots = u16::MAX;
        }
        slot
    }

    /// Save the current local slot watermark (used when entering a lexical block).
    #[must_use]
    pub const fn save_slot_watermark(&self) -> u16 {
        self.next_slot
    }

    /// Restore the local slot watermark when leaving a lexical block.
    pub fn restore_slot_watermark(&mut self, watermark: u16) {
        self.next_slot = watermark;
    }

    /// Record a 1-based source line number for the next instruction to be emitted.
    pub fn mark_line(&mut self, line: u32) {
        let Ok(line_u16) = u16::try_from(line) else {
            return;
        };
        if self.last_line == Some(line_u16) {
            return;
        }
        self.last_line = Some(line_u16);
        self.line_markers.push((self.items.len(), line_u16));
    }

    /// Register a local variable debug range (`-g:vars`).
    pub fn record_local_var(
        &mut self,
        start: Label,
        end: Label,
        name: String,
        descriptor: String,
        slot: u16,
    ) {
        self.local_vars.push(PendingLocalVar {
            start,
            end,
            name,
            descriptor,
            slot,
        });
    }

    /// Emit a concrete JVM [`Instruction`].
    pub fn emit(&mut self, instr: Instruction) {
        self.items.push(PendingItem::Instr(instr));
    }

    /// Emit a branch to `target`.
    pub fn branch(&mut self, kind: BranchKind, target: Label) {
        self.items.push(PendingItem::Branch(kind, target));
    }

    /// Emit a `tableswitch` instruction.
    pub fn table_switch(&mut self, default: Label, low: i32, high: i32, targets: Vec<Label>) {
        self.items.push(PendingItem::TableSwitch {
            default,
            low,
            high,
            targets,
        });
    }

    /// Emit a `lookupswitch` instruction (pairs will be sorted ascending by key per JVMS §6.5).
    pub fn lookup_switch(&mut self, default: Label, mut pairs: Vec<(i32, Label)>) {
        pairs.sort_by_key(|(k, _)| *k);
        pairs.dedup_by_key(|(k, _)| *k);
        self.items
            .push(PendingItem::LookupSwitch { default, pairs });
    }

    /// Register an exception handler covering `[start, end)` -> `handler` (`catch_type = 0` for catch-all).
    pub fn add_exception(&mut self, start: Label, end: Label, handler: Label, catch_type: u16) {
        self.exceptions.push(PendingException {
            start,
            end,
            handler,
            catch_type,
            annotations: None,
        });
    }

    pub(super) fn annotate_catch(&mut self, annotations: &CodeTypeAnnotations) {
        if !annotations.is_empty()
            && let Some(exception) = self.exceptions.last_mut()
        {
            exception.annotations = Some(Box::new(annotations.clone()));
        }
    }

    pub(super) fn annotate_instruction(
        &mut self,
        tag: u8,
        argument: Option<u8>,
        annotations: CodeTypeAnnotations,
    ) {
        if !annotations.is_empty() {
            self.type_annotations.push((
                self.items.len(),
                AnnotationSite::Instruction { tag, argument },
                annotations,
            ));
        }
    }

    pub(super) fn annotate_local(
        &mut self,
        tag: u8,
        slot: u16,
        end: Label,
        annotations: CodeTypeAnnotations,
    ) {
        self.minimum_slots = self.minimum_slots.max(self.next_slot);
        self.type_annotations.push((
            self.items.len(),
            AnnotationSite::Local { tag, slot, end },
            annotations,
        ));
    }

    fn resolve_annotations(
        &mut self,
        reachable: &[bool],
        item_pcs: &[usize],
        label_pcs: &[usize],
        code_len: u16,
    ) -> CodeTypeAnnotations {
        let mut output = CodeTypeAnnotations::default();
        for (index, site, annotations) in self.type_annotations.drain(..) {
            if matches!(site, AnnotationSite::Instruction { .. })
                && (!reachable.get(index).copied().unwrap_or(false)
                    || matches!(self.items.get(index), Some(PendingItem::Removed)))
            {
                continue;
            }
            let Some(offset) = item_pcs.get(index).and_then(|pc| u16::try_from(*pc).ok()) else {
                continue;
            };
            if offset >= code_len {
                continue;
            }
            let target = match site {
                AnnotationSite::Instruction {
                    tag,
                    argument: Some(type_argument_index),
                } => TargetType::TypeArgument {
                    target_type: tag,
                    offset,
                    type_argument_index,
                },
                AnnotationSite::Instruction {
                    tag,
                    argument: None,
                } => TargetType::Offset {
                    target_type: tag,
                    offset,
                },
                AnnotationSite::Local { tag, slot, end } => {
                    let end_pc = label_pcs
                        .get(end.0 as usize)
                        .and_then(|pc| u16::try_from(*pc).ok())
                        .unwrap_or(code_len);
                    if end_pc <= offset {
                        continue;
                    }
                    TargetType::LocalVar {
                        target_type: tag,
                        local_variable_targets: vec![LocalVariableTarget {
                            start_pc: offset,
                            length: end_pc - offset,
                            index: slot,
                        }],
                    }
                }
            };
            output.append_at(annotations, &target);
        }
        output
    }

    /// Emit an integer constant using the shortest JVM encoding (`iconst_*`, `bipush`, `sipush`, `ldc`).
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn emit_int_const(&mut self, cp: &mut ConstantPoolBuilder, val: i32) -> Result<()> {
        match val {
            -1 => self.emit(Instruction::Iconst_m1),
            0 => self.emit(Instruction::Iconst_0),
            1 => self.emit(Instruction::Iconst_1),
            2 => self.emit(Instruction::Iconst_2),
            3 => self.emit(Instruction::Iconst_3),
            4 => self.emit(Instruction::Iconst_4),
            5 => self.emit(Instruction::Iconst_5),
            v if i8::try_from(v).is_ok() => {
                self.emit(Instruction::Bipush(i8::try_from(v).unwrap_or(0)));
            }
            v if i16::try_from(v).is_ok() => {
                self.emit(Instruction::Sipush(i16::try_from(v).unwrap_or(0)));
            }
            v => {
                let idx = cp.integer(v)?;
                self.emit_ldc(idx);
            }
        }
        Ok(())
    }

    /// Emit a long constant.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn emit_long_const(&mut self, cp: &mut ConstantPoolBuilder, val: i64) -> Result<()> {
        match val {
            0 => self.emit(Instruction::Lconst_0),
            1 => self.emit(Instruction::Lconst_1),
            v => {
                let idx = cp.long(v)?;
                self.emit(Instruction::Ldc2_w(idx));
            }
        }
        Ok(())
    }

    /// Emit a float constant.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn emit_float_const(&mut self, cp: &mut ConstantPoolBuilder, val: f32) -> Result<()> {
        if val.to_bits() == 0.0f32.to_bits() {
            self.emit(Instruction::Fconst_0);
        } else if val.to_bits() == 1.0f32.to_bits() {
            self.emit(Instruction::Fconst_1);
        } else if val.to_bits() == 2.0f32.to_bits() {
            self.emit(Instruction::Fconst_2);
        } else {
            let idx = cp.float(val)?;
            self.emit_ldc(idx);
        }
        Ok(())
    }

    /// Emit a double constant.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool overflows.
    pub fn emit_double_const(&mut self, cp: &mut ConstantPoolBuilder, val: f64) -> Result<()> {
        if val.to_bits() == 0.0f64.to_bits() {
            self.emit(Instruction::Dconst_0);
        } else if val.to_bits() == 1.0f64.to_bits() {
            self.emit(Instruction::Dconst_1);
        } else {
            let idx = cp.double(val)?;
            self.emit(Instruction::Ldc2_w(idx));
        }
        Ok(())
    }

    /// Emit `ldc` or `ldc_w` depending on whether `cp_index <= 255`.
    pub fn emit_ldc(&mut self, cp_index: u16) {
        if let Ok(b) = u8::try_from(cp_index) {
            self.emit(Instruction::Ldc(b));
        } else {
            self.emit(Instruction::Ldc_w(cp_index));
        }
    }

    /// Emit a typed local variable load (`iload`, `lload`, `fload`, `dload`, `aload`, with short & wide forms).
    pub fn emit_load(&mut self, ty: &Type, slot: u16) {
        use crate::ast::PrimitiveKind::{Double, Float, Long};
        match ty {
            Type::Primitive(Long) => match slot {
                0 => self.emit(Instruction::Lload_0),
                1 => self.emit(Instruction::Lload_1),
                2 => self.emit(Instruction::Lload_2),
                3 => self.emit(Instruction::Lload_3),
                s if u8::try_from(s).is_ok() => {
                    self.emit(Instruction::Lload(u8::try_from(s).unwrap_or(0)));
                }
                s => self.emit(Instruction::Lload_w(s)),
            },
            Type::Primitive(Float) => match slot {
                0 => self.emit(Instruction::Fload_0),
                1 => self.emit(Instruction::Fload_1),
                2 => self.emit(Instruction::Fload_2),
                3 => self.emit(Instruction::Fload_3),
                s if u8::try_from(s).is_ok() => {
                    self.emit(Instruction::Fload(u8::try_from(s).unwrap_or(0)));
                }
                s => self.emit(Instruction::Fload_w(s)),
            },
            Type::Primitive(Double) => match slot {
                0 => self.emit(Instruction::Dload_0),
                1 => self.emit(Instruction::Dload_1),
                2 => self.emit(Instruction::Dload_2),
                3 => self.emit(Instruction::Dload_3),
                s if u8::try_from(s).is_ok() => {
                    self.emit(Instruction::Dload(u8::try_from(s).unwrap_or(0)));
                }
                s => self.emit(Instruction::Dload_w(s)),
            },
            Type::Primitive(_) => match slot {
                0 => self.emit(Instruction::Iload_0),
                1 => self.emit(Instruction::Iload_1),
                2 => self.emit(Instruction::Iload_2),
                3 => self.emit(Instruction::Iload_3),
                s if u8::try_from(s).is_ok() => {
                    self.emit(Instruction::Iload(u8::try_from(s).unwrap_or(0)));
                }
                s => self.emit(Instruction::Iload_w(s)),
            },
            _ => match slot {
                0 => self.emit(Instruction::Aload_0),
                1 => self.emit(Instruction::Aload_1),
                2 => self.emit(Instruction::Aload_2),
                3 => self.emit(Instruction::Aload_3),
                s if u8::try_from(s).is_ok() => {
                    self.emit(Instruction::Aload(u8::try_from(s).unwrap_or(0)));
                }
                s => self.emit(Instruction::Aload_w(s)),
            },
        }
    }

    /// Emit a typed local variable store (`istore`, `lstore`, `fstore`, `dstore`, `astore`).
    pub fn emit_store(&mut self, ty: &Type, slot: u16) {
        use crate::ast::PrimitiveKind::{Double, Float, Long};
        match ty {
            Type::Primitive(Long) => match slot {
                0 => self.emit(Instruction::Lstore_0),
                1 => self.emit(Instruction::Lstore_1),
                2 => self.emit(Instruction::Lstore_2),
                3 => self.emit(Instruction::Lstore_3),
                s if u8::try_from(s).is_ok() => {
                    self.emit(Instruction::Lstore(u8::try_from(s).unwrap_or(0)));
                }
                s => self.emit(Instruction::Lstore_w(s)),
            },
            Type::Primitive(Float) => match slot {
                0 => self.emit(Instruction::Fstore_0),
                1 => self.emit(Instruction::Fstore_1),
                2 => self.emit(Instruction::Fstore_2),
                3 => self.emit(Instruction::Fstore_3),
                s if u8::try_from(s).is_ok() => {
                    self.emit(Instruction::Fstore(u8::try_from(s).unwrap_or(0)));
                }
                s => self.emit(Instruction::Fstore_w(s)),
            },
            Type::Primitive(Double) => match slot {
                0 => self.emit(Instruction::Dstore_0),
                1 => self.emit(Instruction::Dstore_1),
                2 => self.emit(Instruction::Dstore_2),
                3 => self.emit(Instruction::Dstore_3),
                s if u8::try_from(s).is_ok() => {
                    self.emit(Instruction::Dstore(u8::try_from(s).unwrap_or(0)));
                }
                s => self.emit(Instruction::Dstore_w(s)),
            },
            Type::Primitive(_) => match slot {
                0 => self.emit(Instruction::Istore_0),
                1 => self.emit(Instruction::Istore_1),
                2 => self.emit(Instruction::Istore_2),
                3 => self.emit(Instruction::Istore_3),
                s if u8::try_from(s).is_ok() => {
                    self.emit(Instruction::Istore(u8::try_from(s).unwrap_or(0)));
                }
                s => self.emit(Instruction::Istore_w(s)),
            },
            _ => match slot {
                0 => self.emit(Instruction::Astore_0),
                1 => self.emit(Instruction::Astore_1),
                2 => self.emit(Instruction::Astore_2),
                3 => self.emit(Instruction::Astore_3),
                s if u8::try_from(s).is_ok() => {
                    self.emit(Instruction::Astore(u8::try_from(s).unwrap_or(0)));
                }
                s => self.emit(Instruction::Astore_w(s)),
            },
        }
    }

    /// Emit `pop` or `pop2` according to `ty`'s slot size (`0` = no-op).
    pub fn emit_pop(&mut self, ty: &Type) {
        match ty.slot_size() {
            1 => self.emit(Instruction::Pop),
            2 => self.emit(Instruction::Pop2),
            _ => {}
        }
    }

    /// Emit `dup` or `dup2` according to `ty`'s slot size.
    pub fn emit_dup(&mut self, ty: &Type) {
        match ty.slot_size() {
            1 => self.emit(Instruction::Dup),
            2 => self.emit(Instruction::Dup2),
            _ => {}
        }
    }

    /// Emit a typed return instruction (`ireturn`, `lreturn`, `freturn`, `dreturn`, `areturn`, `return`).
    pub fn emit_return(&mut self, ty: &Type) {
        use crate::ast::PrimitiveKind::{Double, Float, Long};
        match ty {
            Type::Void => self.emit(Instruction::Return),
            Type::Primitive(Long) => self.emit(Instruction::Lreturn),
            Type::Primitive(Float) => self.emit(Instruction::Freturn),
            Type::Primitive(Double) => self.emit(Instruction::Dreturn),
            Type::Primitive(_) => self.emit(Instruction::Ireturn),
            _ => self.emit(Instruction::Areturn),
        }
    }

    /// Return `true` if the last emitted item is an unconditional control transfer (`return`, `athrow`, `goto`).
    #[must_use]
    pub fn ends_with_terminator(&self) -> bool {
        if let Some(item) = self.items.iter().next_back() {
            return matches!(
                item,
                PendingItem::Branch(BranchKind::Goto, _)
                    | PendingItem::Instr(
                        Instruction::Return
                            | Instruction::Ireturn
                            | Instruction::Lreturn
                            | Instruction::Freturn
                            | Instruction::Dreturn
                            | Instruction::Areturn
                            | Instruction::Athrow,
                    )
            );
        }
        false
    }

    /// Resolve all labels, switches, exception tables, line numbers, `max_stack`, and `max_locals`,
    /// returning a complete [`Attribute::Code`].
    ///
    /// # Errors
    ///
    /// Returns an error if bytecode exceeds 65,535 bytes or stack/local calculation fails.
    #[expect(
        clippy::too_many_lines,
        reason = "bytecode assembly runs reachability pruning, label layout, patching, and attribute emission in sequence"
    )]
    pub fn finish(
        mut self,
        cp: &mut ConstantPoolBuilder,
        method: &Method,
        debug_info: DebugInfo,
    ) -> Result<Attribute> {
        if self.locals_overflow {
            return Err(Error::Internal(
                "method local variables exceed JVM 65535-slot limit".into(),
            ));
        }
        let label_count = self.next_label as usize;
        // Fast path for straight-line methods (zero labels and zero exception handlers, ~60% of methods):
        // skips label tables, BFS reachability VecDeque, branch-widening pass, and exception materialization.
        if label_count == 0
            && self.exceptions.is_empty()
            && self.local_vars.is_empty()
            && self.type_annotations.is_empty()
        {
            return self.finish_straight_line(cp, method, debug_info);
        }

        let mut label_item_idx: Vec<Option<usize>> = vec![None; label_count];
        for (idx, item) in self.items.iter().enumerate() {
            if let PendingItem::Bind(lbl) = item
                && let Some(slot) = label_item_idx.get_mut(lbl.0 as usize)
            {
                *slot = Some(idx);
            }
        }

        // Pass 0: Reachability pruning + pre-layout CFG/peephole optimization (jump-threading,
        // fallthrough goto removal, branch-over-goto inversion, tail-return inlining, zero/null
        // branch folding, and basic-block algebraic/stack peepholes).
        let reachable = optimize_items(
            &mut self.items,
            &self.exceptions,
            &label_item_idx,
            cp.pool(),
            debug_info.vars || !self.type_annotations.is_empty(),
        );

        let mut label_pcs = vec![0usize; label_count];
        let mut item_pcs = vec![0usize; self.items.len() + 1];

        // Pass 1: compute exact byte offsets of every reachable item and label (accounting for 4-byte switch padding).
        let mut wide = vec![false; self.items.len()];
        // Widen monotonically until offsets, including switch alignment, stabilize.
        let pc = loop {
            let mut pc = 0usize;
            for (idx, item) in self.items.iter().enumerate() {
                if let Some(slot) = item_pcs.get_mut(idx) {
                    *slot = pc;
                }
                let is_live = reachable.get(idx).copied().unwrap_or(false);
                match item {
                    PendingItem::Bind(lbl) => {
                        if let Some(lslot) = label_pcs.get_mut(lbl.0 as usize) {
                            *lslot = pc;
                        }
                    }
                    PendingItem::Removed => {}
                    _ if !is_live => {}
                    PendingItem::Instr(ins) => {
                        pc += ins.byte_len(pc);
                    }
                    PendingItem::Branch(kind, _) => {
                        pc += if !wide.get(idx).copied().unwrap_or(false) {
                            3
                        } else if *kind == BranchKind::Goto {
                            5
                        } else {
                            8
                        };
                    }
                    PendingItem::TableSwitch { targets, .. } => {
                        let pad = 3 - (pc % 4);
                        pc += 1 + pad + 12 + 4 * targets.len();
                    }
                    PendingItem::LookupSwitch { pairs, .. } => {
                        let pad = 3 - (pc % 4);
                        pc += 1 + pad + 8 + 8 * pairs.len();
                    }
                }
            }
            if let Some(end_slot) = item_pcs.get_mut(self.items.len()) {
                *end_slot = pc;
            }
            let mut changed = false;
            for (((item, live), is_wide), here) in self
                .items
                .iter()
                .zip(&reachable)
                .zip(&mut wide)
                .zip(&item_pcs)
            {
                if let PendingItem::Branch(_, target) = item
                    && *live
                    && !*is_wide
                {
                    let there = label_pcs
                        .get(target.0 as usize)
                        .ok_or_else(|| Error::Internal("unbound branch target".into()))?;
                    if *there > *here + 32767 || *here > *there + 32768 {
                        *is_wide = true;
                        changed = true;
                    }
                }
            }
            if !changed {
                break pc;
            }
        };
        let code_len = u16::try_from(pc).map_err(|_| {
            Error::Internal(format!(
                "method bytecode length {pc} exceeds JVM 65535-byte limit"
            ))
        })?;

        // Pass 2: materialize reachable instructions with resolved relative byte offsets.
        let mut code = Vec::with_capacity(self.items.len());
        for (idx, item) in self.items.iter().enumerate() {
            if !reachable.get(idx).copied().unwrap_or(false) {
                continue;
            }
            let here = item_pcs.get(idx).copied().unwrap_or(0);
            match item {
                PendingItem::Bind(_) | PendingItem::Removed => {}
                PendingItem::Instr(ins) => code.push(ins.clone()),
                PendingItem::Branch(kind, target) => {
                    let target_pc = label_pcs.get(target.0 as usize).copied().unwrap_or(here);
                    let delta =
                        i32::try_from(target_pc).unwrap_or(0) - i32::try_from(here).unwrap_or(0);
                    if wide.get(idx).copied().unwrap_or(false) {
                        if *kind == BranchKind::Goto {
                            code.push(Instruction::Goto_w(delta));
                        } else {
                            code.push(kind.inverted().instantiate(8));
                            code.push(Instruction::Goto_w(delta - 3));
                        }
                        continue;
                    }
                    let off = i16::try_from(delta).map_err(|_| {
                        Error::Internal(format!("branch offset {delta} out of i16 range"))
                    })?;
                    code.push(kind.instantiate(off));
                }
                PendingItem::TableSwitch {
                    default,
                    low,
                    high,
                    targets,
                } => {
                    let def_pc = label_pcs.get(default.0 as usize).copied().unwrap_or(here);
                    let def_off =
                        i32::try_from(def_pc).unwrap_or(0) - i32::try_from(here).unwrap_or(0);
                    let offsets = targets
                        .iter()
                        .map(|t| {
                            let tpc = label_pcs.get(t.0 as usize).copied().unwrap_or(here);
                            i32::try_from(tpc).unwrap_or(0) - i32::try_from(here).unwrap_or(0)
                        })
                        .collect();
                    code.push(Instruction::Tableswitch(Box::new(TableSwitch {
                        default: def_off,
                        low: *low,
                        high: *high,
                        offsets,
                    })));
                }
                PendingItem::LookupSwitch { default, pairs } => {
                    let def_pc = label_pcs.get(default.0 as usize).copied().unwrap_or(here);
                    let def_off =
                        i32::try_from(def_pc).unwrap_or(0) - i32::try_from(here).unwrap_or(0);
                    let mut map = IndexMap::with_capacity(pairs.len());
                    for (k, t) in pairs {
                        let tpc = label_pcs.get(t.0 as usize).copied().unwrap_or(here);
                        let off =
                            i32::try_from(tpc).unwrap_or(0) - i32::try_from(here).unwrap_or(0);
                        map.insert(*k, off);
                    }
                    code.push(Instruction::Lookupswitch(Box::new(LookupSwitch {
                        default: def_off,
                        pairs: map,
                    })));
                }
            }
        }

        // Materialize exception table (skipping empty ranges where start_pc >= end_pc).
        let mut annotations = self.resolve_annotations(&reachable, &item_pcs, &label_pcs, code_len);
        let mut exception_table = Vec::with_capacity(self.exceptions.len());
        for exc in self.exceptions {
            let start_pc = u16::try_from(label_pcs.get(exc.start.0 as usize).copied().unwrap_or(0))
                .unwrap_or(0);
            let end_pc =
                u16::try_from(label_pcs.get(exc.end.0 as usize).copied().unwrap_or(0)).unwrap_or(0);
            let handler_pc =
                u16::try_from(label_pcs.get(exc.handler.0 as usize).copied().unwrap_or(0))
                    .unwrap_or(0);
            if start_pc < end_pc && handler_pc < code_len {
                if let Some(catch) = exc.annotations {
                    annotations.append_at(
                        *catch,
                        &TargetType::Catch {
                            target_type: 0x42,
                            exception_table_index: u16::try_from(exception_table.len())
                                .unwrap_or(u16::MAX),
                        },
                    );
                }
                exception_table.push(ExceptionTableEntry {
                    range_pc: start_pc..end_pc,
                    handler_pc,
                    catch_type: exc.catch_type,
                });
            }
        }

        // Compute `max_stack` and `max_locals` using `ristretto_classfile`!
        let max_stack = code.max_stack_with_exception_table(cp.pool(), &exception_table)?;
        let mut max_locals = code.max_locals(cp.pool(), method)?.max(self.minimum_slots);

        let mut attributes = Vec::new();
        super::emit_class::push_type_annotation_attrs(
            cp,
            annotations.visible,
            annotations.invisible,
            &mut attributes,
        )?;
        if debug_info.lines && !self.line_markers.is_empty() {
            let mut line_numbers: Vec<LineNumber> = Vec::with_capacity(self.line_markers.len());
            for (item_idx, line) in &self.line_markers {
                let start_pc =
                    u16::try_from(item_pcs.get(*item_idx).copied().unwrap_or(0)).unwrap_or(0);
                if start_pc < code_len {
                    if let Some(last) = line_numbers.last_mut()
                        && last.start_pc == start_pc
                    {
                        last.line_number = *line;
                        if line_numbers.len() >= 2
                            && line_numbers
                                .get(line_numbers.len() - 2)
                                .is_some_and(|prev| prev.line_number == *line)
                        {
                            let _ = line_numbers.pop();
                        }
                        continue;
                    }
                    if line_numbers
                        .last()
                        .is_some_and(|last| last.line_number == *line)
                    {
                        continue;
                    }
                    line_numbers.push(LineNumber {
                        start_pc,
                        line_number: *line,
                    });
                }
            }
            if !line_numbers.is_empty() {
                let name_index = cp.utf8("LineNumberTable")?;
                attributes.push(Attribute::LineNumberTable {
                    name_index,
                    line_numbers,
                });
            }
        }

        if debug_info.vars && !self.local_vars.is_empty() {
            let mut variables = Vec::new();
            for lv in &self.local_vars {
                let start_pc =
                    u16::try_from(label_pcs.get(lv.start.0 as usize).copied().unwrap_or(0))
                        .unwrap_or(0);
                let end_pc = u16::try_from(label_pcs.get(lv.end.0 as usize).copied().unwrap_or(pc))
                    .unwrap_or(code_len);
                if end_pc > start_pc && start_pc < code_len {
                    let lv_width: u16 = if matches!(lv.descriptor.as_str(), "J" | "D") {
                        2
                    } else {
                        1
                    };
                    max_locals = max_locals.max(lv.slot.saturating_add(lv_width));
                    let name_index = cp.utf8(&lv.name)?;
                    let descriptor_index = cp.utf8(&lv.descriptor)?;
                    variables.push(LocalVariableTable {
                        start_pc,
                        length: end_pc - start_pc,
                        name_index,
                        descriptor_index,
                        index: lv.slot,
                    });
                }
            }
            if !variables.is_empty() {
                let name_index = cp.utf8("LocalVariableTable")?;
                attributes.push(Attribute::LocalVariableTable {
                    name_index,
                    variables,
                });
            }
        }

        let name_index = cp.utf8("Code")?;
        Ok(Attribute::Code {
            name_index,
            max_stack,
            max_locals,
            code,
            exception_table,
            attributes,
        })
    }

    /// Straight-line fast path for methods with zero labels and zero exception handlers.
    #[expect(
        clippy::too_many_lines,
        reason = "Straight-line method peepholes, PC calculation, and attribute emission fast path"
    )]
    fn finish_straight_line(
        mut self,
        cp: &mut ConstantPoolBuilder,
        method: &Method,
        debug_info: DebugInfo,
    ) -> Result<Attribute> {
        // 1. Truncate unreachable tail after the first terminating instruction (`*return`/`athrow`).
        let mut live_len = self.items.len();
        for (idx, item) in self.items.iter().enumerate() {
            if let PendingItem::Instr(ins) = item
                && matches!(
                    ins,
                    Instruction::Return
                        | Instruction::Ireturn
                        | Instruction::Lreturn
                        | Instruction::Freturn
                        | Instruction::Dreturn
                        | Instruction::Areturn
                        | Instruction::Athrow
                )
            {
                live_len = idx + 1;
                break;
            }
        }
        self.items.truncate(live_len);

        // 2. Apply the same straight-line local peepholes in-place without allocating reachability tables.
        let pool = cp.pool();
        let preserve_local_vars = debug_info.vars;
        for _round in 0..4 {
            let mut changed = false;
            for i in 0..self.items.len() {
                match self.items.get(i) {
                    Some(PendingItem::Instr(Instruction::Nop)) => {
                        if let Some(slot) = self.items.get_mut(i) {
                            *slot = PendingItem::Removed;
                            changed = true;
                        }
                        continue;
                    }
                    Some(PendingItem::Instr(_)) => {}
                    _ => continue,
                }
                let Some(j) = next_non_removed(&self.items, i + 1) else {
                    continue;
                };
                let remove_pair = match (self.items.get(i), self.items.get(j)) {
                    (
                        Some(PendingItem::Instr(Instruction::Dup)),
                        Some(PendingItem::Instr(Instruction::Pop)),
                    )
                    | (
                        Some(PendingItem::Instr(Instruction::Dup2)),
                        Some(PendingItem::Instr(Instruction::Pop2)),
                    )
                    | (
                        Some(PendingItem::Instr(Instruction::Iconst_0)),
                        Some(PendingItem::Instr(
                            Instruction::Iadd
                            | Instruction::Isub
                            | Instruction::Ior
                            | Instruction::Ixor,
                        )),
                    )
                    | (
                        Some(PendingItem::Instr(Instruction::Iconst_1)),
                        Some(PendingItem::Instr(Instruction::Imul | Instruction::Idiv)),
                    )
                    | (
                        Some(PendingItem::Instr(Instruction::Lconst_0)),
                        Some(PendingItem::Instr(
                            Instruction::Ladd
                            | Instruction::Lsub
                            | Instruction::Lor
                            | Instruction::Lxor,
                        )),
                    )
                    | (
                        Some(PendingItem::Instr(Instruction::Lconst_1)),
                        Some(PendingItem::Instr(Instruction::Lmul | Instruction::Ldiv)),
                    ) => true,
                    (Some(PendingItem::Instr(ins)), Some(PendingItem::Instr(Instruction::Pop)))
                        if is_pure_single_push(ins, pool) =>
                    {
                        true
                    }
                    (
                        Some(PendingItem::Instr(ins)),
                        Some(PendingItem::Instr(Instruction::Pop2)),
                    ) if is_pure_double_push(ins, pool) => true,
                    (Some(PendingItem::Instr(st)), Some(PendingItem::Instr(ld)))
                        if !preserve_local_vars
                            && let Some((sk, s_slot)) = store_slot(st)
                            && load_slot(ld) == Some((sk, s_slot))
                            && let Some(k) = next_non_removed(&self.items, j + 1)
                            && let Some(PendingItem::Instr(ret_ins)) = self.items.get(k)
                            && return_slot_kind(ret_ins) == Some(sk) =>
                    {
                        true
                    }
                    _ => false,
                };
                if remove_pair {
                    if let Some(si) = self.items.get_mut(i) {
                        *si = PendingItem::Removed;
                    }
                    if let Some(sj) = self.items.get_mut(j) {
                        *sj = PendingItem::Removed;
                    }
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        // 3. Single pass to compute PCs (only allocating item_pcs if line_markers exist) and materialize instructions.
        let need_lines = debug_info.lines && !self.line_markers.is_empty();
        let mut item_pcs = if need_lines {
            Vec::with_capacity(self.items.len() + 1)
        } else {
            Vec::new()
        };
        let mut code = Vec::with_capacity(self.items.len());
        let mut pc = 0usize;
        for item in self.items {
            if need_lines {
                item_pcs.push(pc);
            }
            if let PendingItem::Instr(ins) = item {
                pc += ins.byte_len(pc);
                code.push(ins);
            }
        }
        if need_lines {
            item_pcs.push(pc);
        }
        let code_len = u16::try_from(pc).map_err(|_| {
            Error::Internal(format!(
                "method bytecode length {pc} exceeds JVM 65535-byte limit"
            ))
        })?;

        let max_stack = code.max_stack_with_exception_table(cp.pool(), &[])?;
        let max_locals = code.max_locals(cp.pool(), method)?.max(self.minimum_slots);

        let mut attributes = Vec::new();
        if need_lines {
            let mut line_numbers: Vec<LineNumber> = Vec::with_capacity(self.line_markers.len());
            for (item_idx, line) in &self.line_markers {
                let Some(&raw_pc) = item_pcs.get(*item_idx) else {
                    continue;
                };
                let start_pc = u16::try_from(raw_pc).unwrap_or(0);
                if start_pc < code_len {
                    if let Some(last) = line_numbers.last_mut()
                        && last.start_pc == start_pc
                    {
                        last.line_number = *line;
                        if line_numbers.len() >= 2
                            && line_numbers
                                .get(line_numbers.len() - 2)
                                .is_some_and(|prev| prev.line_number == *line)
                        {
                            let _ = line_numbers.pop();
                        }
                        continue;
                    }
                    if line_numbers
                        .last()
                        .is_some_and(|last| last.line_number == *line)
                    {
                        continue;
                    }
                    line_numbers.push(LineNumber {
                        start_pc,
                        line_number: *line,
                    });
                }
            }
            if !line_numbers.is_empty() {
                let name_index = cp.utf8("LineNumberTable")?;
                attributes.push(Attribute::LineNumberTable {
                    name_index,
                    line_numbers,
                });
            }
        }

        let name_index = cp.utf8("Code")?;
        Ok(Attribute::Code {
            name_index,
            max_stack,
            max_locals,
            code,
            exception_table: Vec::new(),
            attributes,
        })
    }
}

/// Compute per-item reachability over `items` and active `exceptions`.
#[expect(
    clippy::too_many_lines,
    reason = "BFS reachability over pending bytecode items and active exception handlers"
)]
fn compute_reachability(
    items: &[PendingItem],
    exceptions: &[PendingException],
    label_item_idx: &[Option<usize>],
) -> Vec<bool> {
    let mut reachable = vec![false; items.len()];
    let Some(first) = reachable.first_mut() else {
        return reachable;
    };
    let mut worklist = std::collections::VecDeque::new();
    *first = true;
    worklist.push_back(0usize);
    loop {
        while let Some(idx) = worklist.pop_front() {
            let Some(item) = items.get(idx) else {
                continue;
            };
            let mut mark = |next: usize| {
                if let Some(r) = reachable.get_mut(next)
                    && !*r
                {
                    *r = true;
                    worklist.push_back(next);
                }
            };
            match item {
                PendingItem::Bind(_) | PendingItem::Removed => {
                    if idx + 1 < items.len() {
                        mark(idx + 1);
                    }
                }
                PendingItem::Instr(ins) => {
                    let is_term = matches!(
                        ins,
                        Instruction::Return
                            | Instruction::Ireturn
                            | Instruction::Lreturn
                            | Instruction::Freturn
                            | Instruction::Dreturn
                            | Instruction::Areturn
                            | Instruction::Athrow
                    );
                    if !is_term && idx + 1 < items.len() {
                        mark(idx + 1);
                    }
                }
                PendingItem::Branch(kind, target) => {
                    if let Some(tidx) = label_item_idx.get(target.0 as usize).copied().flatten() {
                        mark(tidx);
                    }
                    if !matches!(kind, BranchKind::Goto) && idx + 1 < items.len() {
                        mark(idx + 1);
                    }
                }
                PendingItem::TableSwitch {
                    default, targets, ..
                } => {
                    if let Some(didx) = label_item_idx.get(default.0 as usize).copied().flatten() {
                        mark(didx);
                    }
                    for t in targets {
                        if let Some(tidx) = label_item_idx.get(t.0 as usize).copied().flatten() {
                            mark(tidx);
                        }
                    }
                }
                PendingItem::LookupSwitch { default, pairs } => {
                    if let Some(didx) = label_item_idx.get(default.0 as usize).copied().flatten() {
                        mark(didx);
                    }
                    for (_, t) in pairs {
                        if let Some(tidx) = label_item_idx.get(t.0 as usize).copied().flatten() {
                            mark(tidx);
                        }
                    }
                }
            }
        }
        let mut added_handler = false;
        for exc in exceptions {
            let Some(s_idx) = label_item_idx.get(exc.start.0 as usize).copied().flatten() else {
                continue;
            };
            let Some(e_idx) = label_item_idx.get(exc.end.0 as usize).copied().flatten() else {
                continue;
            };
            let Some(h_idx) = label_item_idx
                .get(exc.handler.0 as usize)
                .copied()
                .flatten()
            else {
                continue;
            };
            if reachable.get(h_idx).copied().unwrap_or(false) {
                continue;
            }
            let range_live = (s_idx..e_idx).any(|j| {
                reachable.get(j).copied().unwrap_or(false)
                    && !matches!(
                        items.get(j),
                        Some(PendingItem::Bind(_) | PendingItem::Removed)
                    )
            });
            if range_live {
                if let Some(r) = reachable.get_mut(h_idx) {
                    *r = true;
                }
                worklist.push_back(h_idx);
                added_handler = true;
            }
        }
        if !added_handler {
            break;
        }
    }
    reachable
}

fn thread_label(items: &[PendingItem], label_item_idx: &[Option<usize>], start: Label) -> Label {
    let mut cur = start;
    for _ in 0..8 {
        let Some(mut idx) = label_item_idx.get(cur.0 as usize).copied().flatten() else {
            break;
        };
        idx += 1;
        while matches!(
            items.get(idx),
            Some(PendingItem::Removed | PendingItem::Bind(_))
        ) {
            idx += 1;
        }
        if let Some(PendingItem::Branch(BranchKind::Goto, next)) = items.get(idx)
            && *next != cur
            && *next != start
        {
            cur = *next;
        } else {
            break;
        }
    }
    cur
}

fn next_non_removed(items: &[PendingItem], mut idx: usize) -> Option<usize> {
    while let Some(item) = items.get(idx) {
        if !matches!(item, PendingItem::Removed) {
            return Some(idx);
        }
        idx += 1;
    }
    None
}

fn target_is_fallthrough(items: &[PendingItem], mut idx: usize, target: Label) -> bool {
    while let Some(item) = items.get(idx) {
        match item {
            PendingItem::Bind(lbl) if *lbl == target => return true,
            PendingItem::Removed | PendingItem::Bind(_) => {}
            _ => return false,
        }
        idx += 1;
    }
    false
}

fn is_pure_single_push(ins: &Instruction, pool: &ristretto_classfile::ConstantPool<'_>) -> bool {
    use ristretto_classfile::Constant;
    match ins {
        Instruction::Aconst_null
        | Instruction::Iconst_m1
        | Instruction::Iconst_0
        | Instruction::Iconst_1
        | Instruction::Iconst_2
        | Instruction::Iconst_3
        | Instruction::Iconst_4
        | Instruction::Iconst_5
        | Instruction::Fconst_0
        | Instruction::Fconst_1
        | Instruction::Fconst_2
        | Instruction::Bipush(_)
        | Instruction::Sipush(_)
        | Instruction::Iload(_)
        | Instruction::Iload_w(_)
        | Instruction::Iload_0
        | Instruction::Iload_1
        | Instruction::Iload_2
        | Instruction::Iload_3
        | Instruction::Fload(_)
        | Instruction::Fload_w(_)
        | Instruction::Fload_0
        | Instruction::Fload_1
        | Instruction::Fload_2
        | Instruction::Fload_3
        | Instruction::Aload(_)
        | Instruction::Aload_w(_)
        | Instruction::Aload_0
        | Instruction::Aload_1
        | Instruction::Aload_2
        | Instruction::Aload_3 => true,
        Instruction::Ldc(idx) => matches!(
            pool.get(u16::from(*idx)),
            Some(Constant::Integer(_) | Constant::Float(_) | Constant::String(_))
        ),
        Instruction::Ldc_w(idx) => matches!(
            pool.get(*idx),
            Some(Constant::Integer(_) | Constant::Float(_) | Constant::String(_))
        ),
        _ => false,
    }
}

fn is_pure_double_push(ins: &Instruction, pool: &ristretto_classfile::ConstantPool<'_>) -> bool {
    use ristretto_classfile::Constant;
    match ins {
        Instruction::Lconst_0
        | Instruction::Lconst_1
        | Instruction::Dconst_0
        | Instruction::Dconst_1
        | Instruction::Lload(_)
        | Instruction::Lload_w(_)
        | Instruction::Lload_0
        | Instruction::Lload_1
        | Instruction::Lload_2
        | Instruction::Lload_3
        | Instruction::Dload(_)
        | Instruction::Dload_w(_)
        | Instruction::Dload_0
        | Instruction::Dload_1
        | Instruction::Dload_2
        | Instruction::Dload_3 => true,
        Instruction::Ldc2_w(idx) => {
            matches!(
                pool.get(*idx),
                Some(Constant::Long(_) | Constant::Double(_))
            )
        }
        _ => false,
    }
}

fn target_return_instr(
    items: &[PendingItem],
    label_item_idx: &[Option<usize>],
    target: Label,
) -> Option<Instruction> {
    let mut idx = label_item_idx.get(target.0 as usize).copied().flatten()?;
    idx += 1;
    while matches!(
        items.get(idx),
        Some(PendingItem::Removed | PendingItem::Bind(_))
    ) {
        idx += 1;
    }
    match items.get(idx) {
        Some(PendingItem::Instr(
            ins @ (Instruction::Return
            | Instruction::Ireturn
            | Instruction::Lreturn
            | Instruction::Freturn
            | Instruction::Dreturn
            | Instruction::Areturn),
        )) => Some(ins.clone()),
        _ => None,
    }
}

const fn cond_branch_pop(kind: BranchKind) -> Option<Instruction> {
    match kind {
        BranchKind::Goto => None,
        BranchKind::Ifeq
        | BranchKind::Ifne
        | BranchKind::Iflt
        | BranchKind::Ifge
        | BranchKind::Ifgt
        | BranchKind::Ifle
        | BranchKind::Ifnull
        | BranchKind::Ifnonnull => Some(Instruction::Pop),
        BranchKind::IfIcmpeq
        | BranchKind::IfIcmpne
        | BranchKind::IfIcmplt
        | BranchKind::IfIcmpge
        | BranchKind::IfIcmpgt
        | BranchKind::IfIcmple
        | BranchKind::IfAcmpeq
        | BranchKind::IfAcmpne => Some(Instruction::Pop2),
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum SlotKind {
    Int,
    Long,
    Float,
    Double,
    Ref,
}

const fn store_slot(ins: &Instruction) -> Option<(SlotKind, u16)> {
    match ins {
        Instruction::Istore_0 => Some((SlotKind::Int, 0)),
        Instruction::Istore_1 => Some((SlotKind::Int, 1)),
        Instruction::Istore_2 => Some((SlotKind::Int, 2)),
        Instruction::Istore_3 => Some((SlotKind::Int, 3)),
        Instruction::Istore(i) => Some((SlotKind::Int, *i as u16)),
        Instruction::Istore_w(i) => Some((SlotKind::Int, *i)),
        Instruction::Lstore_0 => Some((SlotKind::Long, 0)),
        Instruction::Lstore_1 => Some((SlotKind::Long, 1)),
        Instruction::Lstore_2 => Some((SlotKind::Long, 2)),
        Instruction::Lstore_3 => Some((SlotKind::Long, 3)),
        Instruction::Lstore(i) => Some((SlotKind::Long, *i as u16)),
        Instruction::Lstore_w(i) => Some((SlotKind::Long, *i)),
        Instruction::Fstore_0 => Some((SlotKind::Float, 0)),
        Instruction::Fstore_1 => Some((SlotKind::Float, 1)),
        Instruction::Fstore_2 => Some((SlotKind::Float, 2)),
        Instruction::Fstore_3 => Some((SlotKind::Float, 3)),
        Instruction::Fstore(i) => Some((SlotKind::Float, *i as u16)),
        Instruction::Fstore_w(i) => Some((SlotKind::Float, *i)),
        Instruction::Dstore_0 => Some((SlotKind::Double, 0)),
        Instruction::Dstore_1 => Some((SlotKind::Double, 1)),
        Instruction::Dstore_2 => Some((SlotKind::Double, 2)),
        Instruction::Dstore_3 => Some((SlotKind::Double, 3)),
        Instruction::Dstore(i) => Some((SlotKind::Double, *i as u16)),
        Instruction::Dstore_w(i) => Some((SlotKind::Double, *i)),
        Instruction::Astore_0 => Some((SlotKind::Ref, 0)),
        Instruction::Astore_1 => Some((SlotKind::Ref, 1)),
        Instruction::Astore_2 => Some((SlotKind::Ref, 2)),
        Instruction::Astore_3 => Some((SlotKind::Ref, 3)),
        Instruction::Astore(i) => Some((SlotKind::Ref, *i as u16)),
        Instruction::Astore_w(i) => Some((SlotKind::Ref, *i)),
        _ => None,
    }
}

const fn load_slot(ins: &Instruction) -> Option<(SlotKind, u16)> {
    match ins {
        Instruction::Iload_0 => Some((SlotKind::Int, 0)),
        Instruction::Iload_1 => Some((SlotKind::Int, 1)),
        Instruction::Iload_2 => Some((SlotKind::Int, 2)),
        Instruction::Iload_3 => Some((SlotKind::Int, 3)),
        Instruction::Iload(i) => Some((SlotKind::Int, *i as u16)),
        Instruction::Iload_w(i) => Some((SlotKind::Int, *i)),
        Instruction::Lload_0 => Some((SlotKind::Long, 0)),
        Instruction::Lload_1 => Some((SlotKind::Long, 1)),
        Instruction::Lload_2 => Some((SlotKind::Long, 2)),
        Instruction::Lload_3 => Some((SlotKind::Long, 3)),
        Instruction::Lload(i) => Some((SlotKind::Long, *i as u16)),
        Instruction::Lload_w(i) => Some((SlotKind::Long, *i)),
        Instruction::Fload_0 => Some((SlotKind::Float, 0)),
        Instruction::Fload_1 => Some((SlotKind::Float, 1)),
        Instruction::Fload_2 => Some((SlotKind::Float, 2)),
        Instruction::Fload_3 => Some((SlotKind::Float, 3)),
        Instruction::Fload(i) => Some((SlotKind::Float, *i as u16)),
        Instruction::Fload_w(i) => Some((SlotKind::Float, *i)),
        Instruction::Dload_0 => Some((SlotKind::Double, 0)),
        Instruction::Dload_1 => Some((SlotKind::Double, 1)),
        Instruction::Dload_2 => Some((SlotKind::Double, 2)),
        Instruction::Dload_3 => Some((SlotKind::Double, 3)),
        Instruction::Dload(i) => Some((SlotKind::Double, *i as u16)),
        Instruction::Dload_w(i) => Some((SlotKind::Double, *i)),
        Instruction::Aload_0 => Some((SlotKind::Ref, 0)),
        Instruction::Aload_1 => Some((SlotKind::Ref, 1)),
        Instruction::Aload_2 => Some((SlotKind::Ref, 2)),
        Instruction::Aload_3 => Some((SlotKind::Ref, 3)),
        Instruction::Aload(i) => Some((SlotKind::Ref, *i as u16)),
        Instruction::Aload_w(i) => Some((SlotKind::Ref, *i)),
        _ => None,
    }
}

const fn return_slot_kind(ins: &Instruction) -> Option<SlotKind> {
    match ins {
        Instruction::Ireturn => Some(SlotKind::Int),
        Instruction::Lreturn => Some(SlotKind::Long),
        Instruction::Freturn => Some(SlotKind::Float),
        Instruction::Dreturn => Some(SlotKind::Double),
        Instruction::Areturn => Some(SlotKind::Ref),
        _ => None,
    }
}

fn any_exception_covers(
    exceptions: &[PendingException],
    label_item_idx: &[Option<usize>],
    idx: usize,
) -> bool {
    exceptions.iter().any(|exc| {
        let Some(s) = label_item_idx.get(exc.start.0 as usize).copied().flatten() else {
            return false;
        };
        let Some(e) = label_item_idx.get(exc.end.0 as usize).copied().flatten() else {
            return false;
        };
        s <= idx && idx < e
    })
}

const fn icmp_to_zero_branch(kind: BranchKind) -> Option<BranchKind> {
    match kind {
        BranchKind::IfIcmpeq => Some(BranchKind::Ifeq),
        BranchKind::IfIcmpne => Some(BranchKind::Ifne),
        BranchKind::IfIcmplt => Some(BranchKind::Iflt),
        BranchKind::IfIcmpge => Some(BranchKind::Ifge),
        BranchKind::IfIcmpgt => Some(BranchKind::Ifgt),
        BranchKind::IfIcmple => Some(BranchKind::Ifle),
        _ => None,
    }
}

/// Pre-layout CFG and basic-block peephole optimizer. Preserves `items` length and `Bind`
/// positions so `line_markers`, `exceptions`, and `local_vars` remain exact.
#[expect(
    clippy::too_many_lines,
    reason = "Fixed-point reachability, jump-threading, branch inversion, and safe local peepholes"
)]
fn optimize_items(
    items: &mut [PendingItem],
    exceptions: &[PendingException],
    label_item_idx: &[Option<usize>],
    pool: &ristretto_classfile::ConstantPool<'_>,
    preserve_local_vars: bool,
) -> Vec<bool> {
    let mut reachable = compute_reachability(items, exceptions, label_item_idx);
    for (item, &live) in items.iter_mut().zip(&reachable) {
        if !live && !matches!(item, PendingItem::Bind(_) | PendingItem::Removed) {
            *item = PendingItem::Removed;
        }
    }

    for _round in 0..4 {
        let mut changed = false;

        // 1. Jump-threading across branches and switches.
        for idx in 0..items.len() {
            match items.get(idx) {
                Some(PendingItem::Branch(_, target)) => {
                    let threaded = thread_label(items, label_item_idx, *target);
                    if threaded != *target
                        && let Some(PendingItem::Branch(_, slot)) = items.get_mut(idx)
                    {
                        *slot = threaded;
                        changed = true;
                    }
                }
                Some(PendingItem::TableSwitch {
                    default, targets, ..
                }) => {
                    let new_def = thread_label(items, label_item_idx, *default);
                    let mut new_targets: Option<Vec<Label>> = None;
                    for (t_i, &t) in targets.iter().enumerate() {
                        let th = thread_label(items, label_item_idx, t);
                        if th != t {
                            let vec = new_targets.get_or_insert_with(|| targets.clone());
                            if let Some(slot) = vec.get_mut(t_i) {
                                *slot = th;
                            }
                        }
                    }
                    if (new_def != *default || new_targets.is_some())
                        && let Some(PendingItem::TableSwitch {
                            default: d_slot,
                            targets: t_slot,
                            ..
                        }) = items.get_mut(idx)
                    {
                        *d_slot = new_def;
                        if let Some(nt) = new_targets {
                            *t_slot = nt;
                        }
                        changed = true;
                    }
                }
                Some(PendingItem::LookupSwitch { default, pairs }) => {
                    let new_def = thread_label(items, label_item_idx, *default);
                    let mut new_pairs: Option<Vec<(i32, Label)>> = None;
                    for (p_i, &(k, t)) in pairs.iter().enumerate() {
                        let th = thread_label(items, label_item_idx, t);
                        if th != t {
                            let vec = new_pairs.get_or_insert_with(|| pairs.clone());
                            if let Some(slot) = vec.get_mut(p_i) {
                                *slot = (k, th);
                            }
                        }
                    }
                    if (new_def != *default || new_pairs.is_some())
                        && let Some(PendingItem::LookupSwitch {
                            default: d_slot,
                            pairs: p_slot,
                        }) = items.get_mut(idx)
                    {
                        *d_slot = new_def;
                        if let Some(np) = new_pairs {
                            *p_slot = np;
                        }
                        changed = true;
                    }
                }
                _ => {}
            }
        }

        // 2. Fallthrough `goto` elimination, branch-over-goto inversion, and local peepholes.
        for i in 0..items.len() {
            match items.get(i) {
                Some(PendingItem::Instr(Instruction::Nop)) => {
                    if let Some(slot) = items.get_mut(i) {
                        *slot = PendingItem::Removed;
                        changed = true;
                    }
                    continue;
                }
                Some(PendingItem::Branch(BranchKind::Goto, target)) => {
                    let target = *target;
                    if target_is_fallthrough(items, i + 1, target) {
                        if let Some(slot) = items.get_mut(i) {
                            *slot = PendingItem::Removed;
                            changed = true;
                        }
                    } else if let Some(ret_ins) = target_return_instr(items, label_item_idx, target)
                        && let Some(slot) = items.get_mut(i)
                    {
                        *slot = PendingItem::Instr(ret_ins);
                        changed = true;
                    }
                    continue;
                }
                Some(PendingItem::Branch(cond, l1)) => {
                    let cond = *cond;
                    let l1 = *l1;
                    // `if_cc L1; L1:` => `pop`/`pop2` (fallthrough conditional branch).
                    if target_is_fallthrough(items, i + 1, l1)
                        && let Some(pop_ins) = cond_branch_pop(cond)
                    {
                        if let Some(si) = items.get_mut(i) {
                            *si = PendingItem::Instr(pop_ins);
                            changed = true;
                        }
                        continue;
                    }
                    // `if_cc L1; goto L2; L1:` => `if_!cc L2; L1:` (no Bind between `i` and `j`).
                    if let Some(j) = next_non_removed(items, i + 1)
                        && let Some(PendingItem::Branch(BranchKind::Goto, l2)) = items.get(j)
                        && *l2 != l1
                        && target_is_fallthrough(items, j + 1, l1)
                    {
                        let l2 = *l2;
                        if let Some(si) = items.get_mut(i) {
                            *si = PendingItem::Branch(cond.inverted(), l2);
                        }
                        if let Some(sj) = items.get_mut(j) {
                            *sj = PendingItem::Removed;
                        }
                        changed = true;
                    }
                    continue;
                }
                Some(PendingItem::Instr(_)) => {}
                _ => continue,
            }

            let Some(j) = next_non_removed(items, i + 1) else {
                continue;
            };
            let action = match (items.get(i), items.get(j)) {
                (
                    Some(PendingItem::Instr(Instruction::Dup)),
                    Some(PendingItem::Instr(Instruction::Pop)),
                )
                | (
                    Some(PendingItem::Instr(Instruction::Dup2)),
                    Some(PendingItem::Instr(Instruction::Pop2)),
                )
                | (
                    Some(PendingItem::Instr(Instruction::Iconst_0)),
                    Some(
                        PendingItem::Instr(
                            Instruction::Iadd
                            | Instruction::Isub
                            | Instruction::Ior
                            | Instruction::Ixor,
                        )
                        | PendingItem::Branch(BranchKind::Ifne, _),
                    ),
                )
                | (
                    Some(PendingItem::Instr(Instruction::Iconst_1)),
                    Some(
                        PendingItem::Instr(Instruction::Imul | Instruction::Idiv)
                        | PendingItem::Branch(BranchKind::Ifeq, _),
                    ),
                )
                | (
                    Some(PendingItem::Instr(Instruction::Lconst_0)),
                    Some(PendingItem::Instr(
                        Instruction::Ladd
                        | Instruction::Lsub
                        | Instruction::Lor
                        | Instruction::Lxor,
                    )),
                )
                | (
                    Some(PendingItem::Instr(Instruction::Lconst_1)),
                    Some(PendingItem::Instr(Instruction::Lmul | Instruction::Ldiv)),
                ) => Some(None),
                (Some(PendingItem::Instr(ins)), Some(PendingItem::Instr(Instruction::Pop)))
                    if is_pure_single_push(ins, pool) =>
                {
                    Some(None)
                }
                (Some(PendingItem::Instr(ins)), Some(PendingItem::Instr(Instruction::Pop2)))
                    if is_pure_double_push(ins, pool) =>
                {
                    Some(None)
                }
                (Some(PendingItem::Instr(st)), Some(PendingItem::Instr(ld)))
                    if !preserve_local_vars
                        && let Some((sk, s_slot)) = store_slot(st)
                        && load_slot(ld) == Some((sk, s_slot))
                        && let Some(k) = next_non_removed(items, j + 1)
                        && let Some(PendingItem::Instr(ret_ins)) = items.get(k)
                        && return_slot_kind(ret_ins) == Some(sk)
                        && !any_exception_covers(exceptions, label_item_idx, j)
                        && !any_exception_covers(exceptions, label_item_idx, k) =>
                {
                    Some(None)
                }
                (
                    Some(PendingItem::Instr(Instruction::Iconst_0)),
                    Some(PendingItem::Branch(BranchKind::Ifeq, target)),
                )
                | (
                    Some(PendingItem::Instr(Instruction::Iconst_1)),
                    Some(PendingItem::Branch(BranchKind::Ifne, target)),
                ) => Some(Some(PendingItem::Branch(BranchKind::Goto, *target))),
                (
                    Some(PendingItem::Instr(Instruction::Iconst_0)),
                    Some(PendingItem::Branch(bk, target)),
                ) => icmp_to_zero_branch(*bk).map(|zbk| Some(PendingItem::Branch(zbk, *target))),
                (
                    Some(PendingItem::Instr(Instruction::Aconst_null)),
                    Some(PendingItem::Branch(BranchKind::IfAcmpeq, target)),
                ) => Some(Some(PendingItem::Branch(BranchKind::Ifnull, *target))),
                (
                    Some(PendingItem::Instr(Instruction::Aconst_null)),
                    Some(PendingItem::Branch(BranchKind::IfAcmpne, target)),
                ) => Some(Some(PendingItem::Branch(BranchKind::Ifnonnull, *target))),
                _ => None,
            };
            if let Some(replacement) = action {
                if let Some(si) = items.get_mut(i) {
                    *si = PendingItem::Removed;
                }
                if let Some(sj) = items.get_mut(j) {
                    *sj = replacement.unwrap_or(PendingItem::Removed);
                }
                changed = true;
            }
        }

        if !changed {
            break;
        }
        reachable = compute_reachability(items, exceptions, label_item_idx);
        for (item, &live) in items.iter_mut().zip(&reachable) {
            if !live && !matches!(item, PendingItem::Bind(_) | PendingItem::Removed) {
                *item = PendingItem::Removed;
            }
        }
    }

    reachable
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_propagates_invalid_stack_calculation() {
        let mut cp = ConstantPoolBuilder::new();
        let method = Method {
            descriptor_index: cp.utf8("()V").expect("descriptor"),
            ..Method::default()
        };
        let mut code = CodeBuilder::new(1);
        code.emit(Instruction::Multianewarray(
            cp.class("[I").expect("array"),
            0,
        ));
        code.emit(Instruction::Return);
        assert!(code.finish(&mut cp, &method, DebugInfo::default()).is_err());
    }

    #[test]
    fn finish_propagates_invalid_local_calculation() {
        let mut cp = ConstantPoolBuilder::new();
        let mut code = CodeBuilder::new(1);
        code.emit(Instruction::Return);
        // An absent descriptor makes the parameter slot count unknowable.
        assert!(
            code.finish(&mut cp, &Method::default(), DebugInfo::default())
                .is_err()
        );
    }

    #[test]
    fn test_branch_invert_and_spill_operands() {
        let kinds = [
            BranchKind::Goto,
            BranchKind::Ifeq,
            BranchKind::Ifne,
            BranchKind::Iflt,
            BranchKind::Ifge,
            BranchKind::Ifgt,
            BranchKind::Ifle,
            BranchKind::IfIcmpeq,
            BranchKind::IfIcmpne,
            BranchKind::IfIcmplt,
            BranchKind::IfIcmpge,
            BranchKind::IfIcmpgt,
            BranchKind::IfIcmple,
            BranchKind::IfAcmpeq,
            BranchKind::IfAcmpne,
            BranchKind::Ifnull,
            BranchKind::Ifnonnull,
        ];
        for kind in kinds {
            assert_eq!(kind.inverted().inverted(), kind);
        }

        let cp = ConstantPoolBuilder::new();
        let mut cb = CodeBuilder::new(1);
        let l1 = cb.new_label();
        let l2 = cb.new_label();
        let l3 = cb.new_label();
        let l4 = cb.new_label();
        let l_handler = cb.new_label();
        cb.add_exception(l1, l2, l_handler, 0);
        cb.bind(l1);
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Iconst_2);
        cb.emit(Instruction::Swap);
        cb.emit(Instruction::Dup);
        cb.branch(BranchKind::Ifeq, l2);
        cb.branch(BranchKind::Goto, l3);
        cb.bind(l2);
        cb.table_switch(l4, 0, 1, vec![l3, l4]);
        cb.bind(l3);
        cb.lookup_switch(l4, vec![(10, l4)]);
        cb.bind(l4);
        cb.emit(Instruction::Return);
        cb.bind(l_handler);
        cb.emit(Instruction::Lconst_0);
        cb.emit(Instruction::Dconst_0);
        cb.emit(Instruction::Fconst_0);
        cb.emit(Instruction::Iconst_1);
        let spilled = cb.spill_operands(&cp).expect("spill_operands");
        assert!(spilled.len() >= 4);
    }

    #[test]
    fn test_peephole_wide_slots_pushed_types_and_limits() {
        let mut cp = ConstantPoolBuilder::new();
        let int_idx = cp.integer(123_456).expect("int");
        let flt_idx = cp.float(1.5).expect("float");
        let lng_idx = cp.long(1_000_000_000_000).expect("long");
        let dbl_idx = cp.double(2.5).expect("double");
        let f_j = cp.field_ref("C", "lj", "J").expect("fj");
        let f_d = cp.field_ref("C", "ld", "D").expect("fd");
        let f_f = cp.field_ref("C", "lf", "F").expect("ff");
        let f_i = cp.field_ref("C", "li", "I").expect("fi");
        let bad_ref = cp.utf8("not_a_ref").expect("utf8");

        assert_eq!(
            pushed_type(&Instruction::Ldc_w(int_idx), &cp).expect("int"),
            Type::Primitive(crate::ast::PrimitiveKind::Int)
        );
        assert_eq!(
            pushed_type(&Instruction::Getstatic(f_j), &cp).expect("long"),
            Type::Primitive(crate::ast::PrimitiveKind::Long)
        );
        assert_eq!(
            pushed_type(&Instruction::Getstatic(f_d), &cp).expect("double"),
            Type::Primitive(crate::ast::PrimitiveKind::Double)
        );
        assert_eq!(
            pushed_type(&Instruction::Getstatic(f_f), &cp).expect("float"),
            Type::Primitive(crate::ast::PrimitiveKind::Float)
        );
        assert_eq!(
            pushed_type(&Instruction::Getstatic(f_i), &cp).expect("int"),
            Type::Primitive(crate::ast::PrimitiveKind::Int)
        );
        assert!(pushed_type(&Instruction::Getstatic(bad_ref), &cp).is_err());

        assert!(is_pure_single_push(
            &Instruction::Ldc(u8::try_from(int_idx).expect("u8")),
            cp.pool()
        ));
        assert!(is_pure_single_push(&Instruction::Ldc_w(flt_idx), cp.pool()));
        assert!(is_pure_double_push(&Instruction::Dload_3, cp.pool()));
        assert!(is_pure_double_push(
            &Instruction::Ldc2_w(lng_idx),
            cp.pool()
        ));
        assert!(is_pure_double_push(
            &Instruction::Ldc2_w(dbl_idx),
            cp.pool()
        ));
        assert_eq!(cond_branch_pop(BranchKind::Goto), None);

        for (st, ld, expected_kind, expected_slot) in [
            (
                Instruction::Lstore_w(300),
                Instruction::Lload_w(300),
                SlotKind::Long,
                300,
            ),
            (
                Instruction::Fstore_0,
                Instruction::Fload_0,
                SlotKind::Float,
                0,
            ),
            (
                Instruction::Fstore_2,
                Instruction::Fload_2,
                SlotKind::Float,
                2,
            ),
            (
                Instruction::Fstore_3,
                Instruction::Fload_3,
                SlotKind::Float,
                3,
            ),
            (
                Instruction::Fstore_w(302),
                Instruction::Fload_w(302),
                SlotKind::Float,
                302,
            ),
            (
                Instruction::Dstore_w(304),
                Instruction::Dload_w(304),
                SlotKind::Double,
                304,
            ),
            (
                Instruction::Istore_w(306),
                Instruction::Iload_w(306),
                SlotKind::Int,
                306,
            ),
            (
                Instruction::Astore_w(308),
                Instruction::Aload_w(308),
                SlotKind::Ref,
                308,
            ),
        ] {
            assert!(store_slot(&st) == Some((expected_kind, expected_slot)));
            assert!(load_slot(&ld) == Some((expected_kind, expected_slot)));
        }
    }

    #[test]
    fn test_peephole_nop_and_branch_simplifications() {
        let mut cp = ConstantPoolBuilder::new();
        let method = Method {
            descriptor_index: cp.utf8("(Ljava/lang/Object;)V").expect("desc"),
            ..Method::default()
        };
        let mut cb = CodeBuilder::new(2);
        let l_done = cb.new_label();
        let l_next = cb.new_label();
        cb.mark_line(70_000);
        cb.emit_dup(&Type::Void);
        cb.emit(Instruction::Nop);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Aconst_null);
        cb.branch(BranchKind::IfAcmpeq, l_next);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Aconst_null);
        cb.branch(BranchKind::IfAcmpne, l_done);
        cb.bind(l_next);
        cb.emit(Instruction::Iconst_1);
        cb.branch(BranchKind::Ifne, l_done);
        cb.bind(l_done);
        cb.emit(Instruction::Return);
        let attr = cb
            .finish(&mut cp, &method, DebugInfo::all())
            .expect("finish");
        assert!(matches!(attr, Attribute::Code { .. }));

        // Wide goto (`Goto_w`) over > 32767 bytes of live code.
    }

    #[test]
    fn test_wide_goto_and_bytecode_length_limit() {
        let mut cp = ConstantPoolBuilder::new();
        let void_method = Method {
            descriptor_index: cp.utf8("()V").expect("void"),
            ..Method::default()
        };
        let mut wide_cb = CodeBuilder::new(1);
        let l_start = wide_cb.new_label();
        let l_end = wide_cb.new_label();
        wide_cb.bind(l_start);
        wide_cb.emit(Instruction::Iconst_0);
        wide_cb.branch(BranchKind::Ifeq, l_end);
        // Emit > 33000 bytes of live instructions so the backward goto needs `Goto_w`.
        for _ in 0..17_000 {
            wide_cb.emit(Instruction::Iconst_0);
            wide_cb.emit(Instruction::Istore_0);
        }
        wide_cb.branch(BranchKind::Goto, l_start);
        wide_cb.bind(l_end);
        wide_cb.emit(Instruction::Return);
        let wide_attr = wide_cb
            .finish(&mut cp, &void_method, DebugInfo::default())
            .expect("wide goto");
        assert!(matches!(wide_attr, Attribute::Code { .. }));

        // Over 65535 bytes of bytecode returns a length-limit error.
        let mut huge_cb = CodeBuilder::new(1);
        for _ in 0..33_000 {
            huge_cb.emit(Instruction::Iconst_0);
            huge_cb.emit(Instruction::Istore_0);
        }
        huge_cb.emit(Instruction::Return);
        assert!(
            huge_cb
                .finish(&mut cp, &void_method, DebugInfo::default())
                .is_err()
        );
    }

    #[test]
    fn test_spill_operands_ignores_unreachable_after_transfers() {
        let cp = ConstantPoolBuilder::new();
        let mut cb = CodeBuilder::new(1);
        let l_join = cb.new_label();
        let l_dead = cb.new_label();
        cb.emit(Instruction::Aload_0);
        cb.branch(BranchKind::Goto, l_join);
        // Dead instructions and dead branch after unconditional Goto must be ignored
        // and must not overwrite `incoming[l_join]` or push bogus operands.
        cb.bind(l_dead);
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Lconst_0);
        cb.branch(BranchKind::Goto, l_join);
        cb.bind(l_join);
        let spilled = cb.spill_operands(&cp).expect("spill_operands");
        assert_eq!(spilled.len(), 1);
        assert_eq!(spilled.first().map(|(_, ty)| ty), Some(&Type::object()));
    }

    #[test]
    fn test_resolve_annotations_skips_dead_and_removed_instructions() {
        let mut cp = ConstantPoolBuilder::new();
        let method = Method {
            descriptor_index: cp.utf8("()V").expect("desc"),
            ..Method::default()
        };
        let ann_ty = cp.utf8("LA;").expect("ann");
        let mk_ann = || CodeTypeAnnotations {
            visible: vec![TypeAnnotation {
                target_type: TargetType::Empty { target_type: 0x13 },
                type_path: Vec::new(),
                type_index: ann_ty,
                elements: Vec::new(),
            }],
            invisible: Vec::new(),
        };
        let mut cb = CodeBuilder::new(1);
        let l_dead = cb.new_label();
        // Live instruction annotation on a `Nop` that peephole removes -> must be skipped.
        cb.annotate_instruction(0x43, None, mk_ann());
        cb.emit(Instruction::Nop);
        // Live instruction annotation on an actual live instruction -> must be kept.
        cb.annotate_instruction(0x44, None, mk_ann());
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Istore_0);
        cb.emit(Instruction::Return);
        // Unreachable block annotation -> must be skipped.
        cb.bind(l_dead);
        cb.annotate_instruction(0x47, Some(0), mk_ann());
        cb.emit(Instruction::Aconst_null);
        cb.emit(Instruction::Return);

        let attr = cb
            .finish(&mut cp, &method, DebugInfo::default())
            .expect("finish");
        let attributes = match &attr {
            Attribute::Code { attributes, .. } => attributes.as_slice(),
            other => {
                assert!(matches!(other, Attribute::Code { .. }));
                &[]
            }
        };
        let vis: Vec<&TargetType> = attributes
            .iter()
            .filter_map(|a| match a {
                Attribute::RuntimeVisibleTypeAnnotations {
                    type_annotations, ..
                } => Some(type_annotations.iter().map(|t| &t.target_type)),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(
            vis,
            vec![&TargetType::Offset {
                target_type: 0x44,
                offset: 0,
            }],
            "only the live non-removed instruction annotation should be emitted"
        );
    }

    #[test]
    fn test_code_builder_peephole_wide_goto_and_error_paths() {
        let mut cp = ConstantPoolBuilder::new();
        let method = Method {
            descriptor_index: cp.utf8("()J").expect("desc"),
            ..Method::default()
        };

        // 1. Peephole: Nop, Lconst_1+Lmul, pure push+Pop, pure double push+Pop2, store+load+return
        let mut cb = CodeBuilder::new(4);
        cb.mark_line(10);
        cb.mark_line(10); // duplicate line at same PC
        cb.emit(Instruction::Nop);
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Pop);
        cb.emit(Instruction::Lconst_0);
        cb.emit(Instruction::Pop2);
        cb.emit(Instruction::Lconst_1);
        cb.emit(Instruction::Lconst_1);
        cb.emit(Instruction::Lmul);
        cb.emit(Instruction::Lstore_1);
        cb.emit(Instruction::Lload_1);
        cb.emit(Instruction::Lreturn);
        let attr = cb
            .finish(
                &mut cp,
                &method,
                DebugInfo {
                    lines: true,
                    vars: false,
                    source: false,
                },
            )
            .expect("peephole finish");
        assert!(matches!(attr, Attribute::Code { .. }));

        // 2. Branch relaxation to Goto_w (>32767 bytes)
        let mut cb_wide = CodeBuilder::new(1);
        let target = cb_wide.new_label();
        cb_wide.branch(BranchKind::Goto, target);
        for _ in 0..33_000 {
            cb_wide.emit(Instruction::Iconst_0);
            cb_wide.emit(Instruction::Istore_0);
        }
        cb_wide.bind(target);
        cb_wide.emit(Instruction::Return);
        let void_method = Method {
            descriptor_index: cp.utf8("()V").expect("desc"),
            ..Method::default()
        };
        let wide_attr = cb_wide
            .finish(&mut cp, &void_method, DebugInfo::none())
            .expect("wide goto_w finish");
        assert!(matches!(wide_attr, Attribute::Code { .. }));

        // 3. Method exceeding JVM 65535-byte limit -> Error::Internal
        let mut cb_over = CodeBuilder::new(1);
        for _ in 0..33_000 {
            cb_over.emit(Instruction::Iconst_0);
            cb_over.emit(Instruction::Istore_0);
        }
        cb_over.emit(Instruction::Return);
        assert!(
            cb_over
                .finish(&mut cp, &void_method, DebugInfo::none())
                .is_err()
        );

        // 4. Empty builder & tableswitch/lookupswitch/exception reachability
        let cb_empty = CodeBuilder::new(0);
        assert!(
            cb_empty
                .finish(&mut cp, &void_method, DebugInfo::none())
                .is_ok()
        );

        let mut cb_sw = CodeBuilder::new(2);
        let d_lbl = cb_sw.new_label();
        let t1 = cb_sw.new_label();
        let h_start = cb_sw.new_label();
        let h_end = cb_sw.new_label();
        let h_lbl = cb_sw.new_label();
        cb_sw.bind(h_start);
        cb_sw.emit(Instruction::Iload_0);
        cb_sw.table_switch(d_lbl, 0, 0, vec![t1]);
        cb_sw.bind(t1);
        cb_sw.emit(Instruction::Iload_0);
        cb_sw.lookup_switch(d_lbl, vec![(1, d_lbl)]);
        cb_sw.bind(d_lbl);
        cb_sw.bind(h_end);
        cb_sw.emit(Instruction::Return);
        cb_sw.bind(h_lbl);
        cb_sw.emit(Instruction::Athrow);
        cb_sw.add_exception(h_start, h_end, h_lbl, 0);
        assert!(
            cb_sw
                .finish(&mut cp, &void_method, DebugInfo::none())
                .is_ok()
        );
    }
}
