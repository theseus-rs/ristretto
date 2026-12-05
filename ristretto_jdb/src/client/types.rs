//! JDWP client reply data structures and shared payload decoders.

use crate::error::Result;
use crate::protocol::{
    ClassStatus, Location, PacketReader, TaggedObjectId, TaggedValue, ThreadStatus, TypeTag,
};

/// Reply from `VirtualMachine.Version` (1, 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmVersion {
    /// Human-readable VM description.
    pub description: String,
    /// Major JDWP version number.
    pub jdwp_major: i32,
    /// Minor JDWP version number.
    pub jdwp_minor: i32,
    /// Target JVM version string (e.g. `java.version`).
    pub vm_version: String,
    /// Target JVM name (e.g. `java.vm.name`).
    pub vm_name: String,
}

/// Entry returned by `VirtualMachine.ClassesBySignature` (1, 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassMatchInfo {
    /// Reference type kind (class, interface, or array).
    pub ref_type_tag: TypeTag,
    /// Reference type ID.
    pub type_id: u64,
    /// Class lifecycle status flags.
    pub status: ClassStatus,
}

/// Entry returned by `VirtualMachine.AllClasses` (1, 3) and `AllClassesWithGeneric` (1, 20).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassInfo {
    /// Reference type kind.
    pub ref_type_tag: TypeTag,
    /// Reference type ID.
    pub type_id: u64,
    /// JNI signature (e.g. `Ljava/lang/String;`).
    pub signature: String,
    /// Optional generic signature (empty if unavailable).
    pub generic_signature: String,
    /// Class lifecycle status flags.
    pub status: ClassStatus,
}

/// Reply from `VirtualMachine.Capabilities` (1, 12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "JDWP VirtualMachine.Capabilities defines 7 boolean flags"
)]
pub struct Capabilities {
    /// VM supports field modification watchpoints.
    pub can_watch_field_modification: bool,
    /// VM supports field access watchpoints.
    pub can_watch_field_access: bool,
    /// VM supports `Method.Bytecodes`.
    pub can_get_bytecodes: bool,
    /// VM supports synthetic attribute queries.
    pub can_get_synthetic_attribute: bool,
    /// VM supports `ThreadReference.OwnedMonitors`.
    pub can_get_owned_monitor_info: bool,
    /// VM supports `ThreadReference.CurrentContendedMonitor`.
    pub can_get_current_contended_monitor: bool,
    /// VM supports `ObjectReference.MonitorInfo`.
    pub can_get_monitor_info: bool,
}

/// Reply from `VirtualMachine.CapabilitiesNew` (1, 17).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "JDWP VirtualMachine.CapabilitiesNew defines 21 boolean flags"
)]
pub struct CapabilitiesNew {
    /// Basic JDWP capabilities.
    pub base: Capabilities,
    /// VM supports `VirtualMachine.RedefineClasses`.
    pub can_redefine_classes: bool,
    /// VM supports adding methods during class redefinition.
    pub can_add_method: bool,
    /// VM supports unrestricted class redefinition.
    pub can_unrestrictedly_redefine_classes: bool,
    /// VM supports `StackFrame.PopFrames`.
    pub can_pop_frames: bool,
    /// VM supports `InstanceOnly` event modifiers.
    pub can_use_instance_filters: bool,
    /// VM supports `ReferenceType.SourceDebugExtension`.
    pub can_get_source_debug_extension: bool,
    /// VM supports requesting `VM_DEATH` events.
    pub can_request_vm_death_event: bool,
    /// VM supports `VirtualMachine.SetDefaultStratum`.
    pub can_set_default_stratum: bool,
    /// VM supports `InstanceCounts`, `Instances`, and `ReferringObjects`.
    pub can_get_instance_info: bool,
    /// VM supports monitor contention and wait events.
    pub can_request_monitor_events: bool,
    /// VM supports `ThreadReference.OwnedMonitorsStackDepthInfo`.
    pub can_get_monitor_frame_info: bool,
    /// VM supports `SourceNameMatch` event modifiers.
    pub can_use_source_name_filters: bool,
    /// VM supports `ReferenceType.ConstantPool`.
    pub can_get_constant_pool: bool,
    /// VM supports `ThreadReference.ForceEarlyReturn`.
    pub can_force_early_return: bool,
}

/// Reply from `VirtualMachine.ClassPaths` (1, 13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassPaths {
    /// Base directory for relative paths.
    pub base_dir: String,
    /// Application classpath entries.
    pub classpaths: Vec<String>,
    /// Bootstrap classpath entries.
    pub boot_classpaths: Vec<String>,
}

/// Field descriptor returned by `ReferenceType.Fields` (2, 4) and `FieldsWithGeneric` (2, 14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldInfo {
    /// Field ID.
    pub field_id: u64,
    /// Field name.
    pub name: String,
    /// JNI field type signature.
    pub signature: String,
    /// Optional generic signature.
    pub generic_signature: String,
    /// JVM access modifier bitmask.
    pub mod_bits: u32,
}

impl FieldInfo {
    /// Returns `true` if `ACC_STATIC` (`0x0008`) is set.
    #[must_use]
    pub fn is_static(&self) -> bool {
        (self.mod_bits & 0x0008) != 0
    }
}

/// Method descriptor returned by `ReferenceType.Methods` (2, 5) and `MethodsWithGeneric` (2, 15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodInfo {
    /// Method ID.
    pub method_id: u64,
    /// Method name (`<init>` for constructors, `<clinit>` for static initializers).
    pub name: String,
    /// JNI method descriptor (e.g. `([Ljava/lang/String;)V`).
    pub signature: String,
    /// Optional generic signature.
    pub generic_signature: String,
    /// JVM access modifier bitmask.
    pub mod_bits: u32,
}

impl MethodInfo {
    /// Returns `true` if the final parameter accepts variable arguments (`ACC_VARARGS`).
    #[must_use]
    pub fn is_varargs(&self) -> bool {
        (self.mod_bits & 0x0080) != 0
    }

    /// Returns `true` if `ACC_STATIC` (`0x0008`) is set.
    #[must_use]
    pub fn is_static(&self) -> bool {
        (self.mod_bits & 0x0008) != 0
    }
}

/// Nested or visible reference type pair (`ref_type_tag`, `type_id`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NestedTypeInfo {
    /// Reference type kind.
    pub ref_type_tag: TypeTag,
    /// Reference type ID.
    pub type_id: u64,
}

/// Constant pool reply from `ReferenceType.ConstantPool` (2, 18).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstantPoolInfo {
    /// Number of constant pool entries (`constant_pool_count`).
    pub count: i32,
    /// Raw constant pool bytes in class file format.
    pub bytes: Vec<u8>,
}

/// Line table entry returned by `Method.LineTable` (6, 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineEntry {
    /// Starting bytecode index for `line_number`.
    pub line_code_index: i64,
    /// 1-based source line number.
    pub line_number: i32,
}

/// Reply from `Method.LineTable` (6, 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineTable {
    /// Lowest valid code index for the method (or `-1` if native/abstract).
    pub start: i64,
    /// Highest valid code index for the method (or `-1` if native/abstract).
    pub end: i64,
    /// Mapping from bytecode indices to source lines.
    pub lines: Vec<LineEntry>,
}

impl LineTable {
    /// Resolves the 1-based source line number covering bytecode `code_index`.
    #[must_use]
    pub fn line_for_bci(&self, code_index: u64) -> Option<i32> {
        let bci = i64::try_from(code_index).ok()?;
        let mut best: Option<LineEntry> = None;
        for &entry in &self.lines {
            if entry.line_code_index <= bci
                && best.is_none_or(|prev| entry.line_code_index >= prev.line_code_index)
            {
                best = Some(entry);
            }
        }
        best.map(|e| e.line_number)
    }

    /// Resolves the first bytecode index matching source `line_number`.
    #[must_use]
    pub fn bci_for_line(&self, line_number: i32) -> Option<u64> {
        self.lines
            .iter()
            .find(|entry| entry.line_number == line_number)
            .and_then(|entry| u64::try_from(entry.line_code_index).ok())
    }
}

/// Local variable slot descriptor returned by `Method.VariableTable` (6, 2) and
/// `VariableTableWithGeneric` (6, 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariableSlot {
    /// First bytecode index where the variable is live.
    pub code_index: u64,
    /// Variable name.
    pub name: String,
    /// JNI type signature.
    pub signature: String,
    /// Optional generic signature.
    pub generic_signature: String,
    /// Bytecode range length where the variable is live.
    pub length: u32,
    /// Local variable table slot index.
    pub slot: i32,
}

impl VariableSlot {
    /// Returns `true` if this variable is in scope at bytecode offset `bci`.
    #[must_use]
    pub fn is_live_at(&self, bci: u64) -> bool {
        let end = self.code_index.saturating_add(u64::from(self.length));
        bci >= self.code_index && (bci < end || (self.length == 0 && bci == self.code_index))
    }
}

/// Reply from `Method.VariableTable` (6, 2) and `VariableTableWithGeneric` (6, 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariableTable {
    /// Number of parameter slots (including `this` for instance methods).
    pub arg_cnt: i32,
    /// Local variable slots.
    pub slots: Vec<VariableSlot>,
}

/// Result of a JDWP method invocation (`ClassType`, `InterfaceType`, or `ObjectReference`).
#[derive(Debug, Clone, PartialEq)]
pub struct InvokeResult {
    /// Value returned by the invoked method.
    pub return_value: TaggedValue,
    /// Uncaught exception thrown by the method (`object_id == 0` if none).
    pub exception: TaggedObjectId,
}

/// Result of `ClassType.NewInstance` (3, 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewInstanceResult {
    /// Newly allocated object (`object_id == 0` if an exception was thrown).
    pub new_object: TaggedObjectId,
    /// Uncaught exception thrown by the constructor (`object_id == 0` if none).
    pub exception: TaggedObjectId,
}

/// Reply from `ObjectReference.MonitorInfo` (9, 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorInfo {
    /// Thread ID currently owning the monitor (`0` if unowned).
    pub owner: u64,
    /// Re-entrant lock acquisition count.
    pub entry_count: i32,
    /// Threads currently waiting for the monitor.
    pub waiters: Vec<u64>,
}

/// Reply from `ThreadReference.Status` (11, 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadStatusInfo {
    /// Thread execution status.
    pub thread_status: ThreadStatus,
    /// Suspend status flags (`SUSPEND_STATUS_SUSPENDED` when suspended).
    pub suspend_status: u32,
}

/// Stack frame entry returned by `ThreadReference.Frames` (11, 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameInfo {
    /// Unique frame ID (valid while the thread remains suspended).
    pub frame_id: u64,
    /// Bytecode location of the frame.
    pub location: Location,
}

/// Entry returned by `ThreadReference.OwnedMonitorsStackDepthInfo` (11, 13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorStackDepthInfo {
    /// Owned monitor object.
    pub monitor: TaggedObjectId,
    /// Stack depth at which the monitor was acquired (`-1` if unknown).
    pub stack_depth: i32,
}

/// Reply from `ThreadGroupReference.Children` (12, 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadGroupChildren {
    /// Live child threads directly in this thread group.
    pub child_threads: Vec<u64>,
    /// Child thread groups directly in this thread group.
    pub child_groups: Vec<u64>,
}

pub(super) fn read_tagged_value_list(r: &mut PacketReader<'_>) -> Result<Vec<TaggedValue>> {
    let count = r.read_count()?;
    let mut values = Vec::with_capacity(count);
    for _ in 0..count {
        values.push(r.read_tagged_value()?);
    }
    Ok(values)
}

pub(super) fn read_nested_type_list(r: &mut PacketReader<'_>) -> Result<Vec<NestedTypeInfo>> {
    let count = r.read_count()?;
    let mut types = Vec::with_capacity(count);
    for _ in 0..count {
        types.push(NestedTypeInfo {
            ref_type_tag: TypeTag::from_u8(r.read_u8()?)?,
            type_id: r.read_reference_type_id()?,
        });
    }
    Ok(types)
}
