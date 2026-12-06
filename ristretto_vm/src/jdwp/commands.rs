//! JDWP command dispatcher implementing all 18 JDWP command sets.

use super::events::{
    EventManager, EventModifier, parse_jdwp_step, write_tagged_return_value, write_tagged_value,
};
use super::ids::IdRegistry;
use super::protocol::{
    CommandPacket, ID_SIZE, PacketReader, PacketWriter, ReplyPacket, command_set, error_code,
    event_kind, invoke_options, suspend_status, tag, thread_status,
};
use crate::JavaObject;
use crate::VM;
use crate::jvmti::{
    BreakpointKey, FieldWatchKey, JVMTI_THREAD_STATE_BLOCKED_ON_MONITOR_ENTER,
    JVMTI_THREAD_STATE_RUNNABLE, JVMTI_THREAD_STATE_TERMINATED, JVMTI_THREAD_STATE_WAITING,
    JVMTI_THREAD_STATE_WAITING_INDEFINITELY, JVMTI_THREAD_STATE_WAITING_WITH_TIMEOUT, JvmtiEnv,
    JvmtiError, JvmtiEvent, PendingThreadAction, SuspendedInvokeError, SuspendedInvokeRequest,
    class_signature, collect_loaded_classes, extract_generic_signature,
};
use ahash::AHashSet;
use parking_lot::RwLock;
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{BaseType, FieldType, JAVA_8, JAVA_9};
use ristretto_classloader::{Class, GcObject, Object, Value};
use ristretto_types::VM as _;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::sync::{mpsc, oneshot};

/// Shared JDWP connection session state accessed by both command handlers and event callbacks.
#[derive(Debug)]
pub(crate) struct JdwpSession {
    pub(crate) vm: Arc<VM>,
    pub(crate) env: JvmtiEnv,
    pub(crate) ids: Arc<IdRegistry>,
    pub(crate) events: Arc<EventManager>,
    pub(crate) outbound_tx: mpsc::UnboundedSender<Vec<u8>>,
    pub(crate) default_stratum: RwLock<Option<String>>,
    pub(crate) include_virtual_threads: bool,
}

/// Outcome of dispatching a single JDWP command packet.
#[derive(Debug)]
pub(crate) struct DispatchOutcome {
    /// Reply packet to write back to the debugger.
    pub(crate) reply: ReplyPacket,
    /// If `true`, terminate this JDWP session cleanly after sending `reply` (`Dispose` / `Exit`).
    pub(crate) close_connection: bool,
    /// Extra packets to flush after sending `reply` (e.g. from `ReleaseEvents`).
    pub(crate) post_packets: Vec<Vec<u8>>,
}

type CmdResult = Result<PacketWriter, u16>;

/// Dispatches an incoming JDWP [`CommandPacket`] to the appropriate command-set handler.
pub(crate) async fn dispatch(session: &Arc<JdwpSession>, packet: CommandPacket) -> DispatchOutcome {
    let mut reader = PacketReader::new(&packet.data);

    // Special lifecycle commands that also close the session or flush held packets.
    if packet.command_set == command_set::VIRTUAL_MACHINE && packet.command == 6 {
        // VirtualMachine.Dispose
        session.events.clear_all(session.vm.jvmti_manager());
        let _ = session.env.resume_all_threads().await;
        return DispatchOutcome {
            reply: ReplyPacket::ok(packet.id, Vec::new()),
            close_connection: true,
            post_packets: Vec::new(),
        };
    }
    if packet.command_set == command_set::VIRTUAL_MACHINE && packet.command == 10 {
        // VirtualMachine.Exit
        let exit_code = reader.read_i32().unwrap_or(0);
        session.vm.request_jdwp_exit(exit_code);
        return DispatchOutcome {
            reply: ReplyPacket::ok(packet.id, Vec::new()),
            close_connection: true,
            post_packets: Vec::new(),
        };
    }
    if packet.command_set == command_set::VIRTUAL_MACHINE && packet.command == 16 {
        // VirtualMachine.ReleaseEvents
        let post_packets = session.events.release_events();
        return DispatchOutcome {
            reply: ReplyPacket::ok(packet.id, Vec::new()),
            close_connection: false,
            post_packets,
        };
    }

    let result = match packet.command_set {
        command_set::VIRTUAL_MACHINE => {
            handle_virtual_machine(session, packet.command, &mut reader).await
        }
        command_set::REFERENCE_TYPE => {
            handle_reference_type(session, packet.command, &mut reader).await
        }
        command_set::CLASS_TYPE => handle_class_type(session, packet.command, &mut reader).await,
        command_set::ARRAY_TYPE => handle_array_type(session, packet.command, &mut reader),
        command_set::INTERFACE_TYPE => {
            handle_interface_type(session, packet.command, &mut reader).await
        }
        command_set::METHOD => handle_method(session, packet.command, &mut reader),
        command_set::OBJECT_REFERENCE => {
            handle_object_reference(session, packet.command, &mut reader).await
        }
        command_set::STRING_REFERENCE => {
            handle_string_reference(session, packet.command, &mut reader)
        }
        command_set::THREAD_REFERENCE => {
            handle_thread_reference(session, packet.command, &mut reader).await
        }
        command_set::THREAD_GROUP_REFERENCE => {
            handle_thread_group_reference(session, packet.command, &mut reader).await
        }
        command_set::ARRAY_REFERENCE => {
            handle_array_reference(session, packet.command, &mut reader)
        }
        command_set::CLASS_LOADER_REFERENCE => {
            handle_class_loader_reference(session, packet.command, &mut reader).await
        }
        command_set::EVENT_REQUEST => {
            handle_event_request(session, packet.command, &mut reader).await
        }
        command_set::STACK_FRAME => handle_stack_frame(session, packet.command, &mut reader).await,
        command_set::CLASS_OBJECT_REFERENCE => {
            handle_class_object_reference(session, packet.command, &mut reader).await
        }
        command_set::MODULE_REFERENCE => {
            handle_module_reference(session, packet.command, &mut reader)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    };

    let reply = match result {
        Ok(writer) => ReplyPacket::ok(packet.id, writer.into_bytes()),
        Err(code) => ReplyPacket::error(packet.id, code),
    };
    DispatchOutcome {
        reply,
        close_connection: false,
        post_packets: Vec::new(),
    }
}

fn map_jvmti_error(error: JvmtiError) -> u16 {
    u16::try_from(error.code()).unwrap_or(error_code::INTERNAL)
}

// ---------------------------------------------------------------------------
// Set 1: VirtualMachine
// ---------------------------------------------------------------------------

#[expect(clippy::too_many_lines)]
async fn handle_virtual_machine(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let mut writer = PacketWriter::new();
    match command {
        // 1: Version
        1 => {
            let vm_version = session.vm.java_version();
            let major = session.vm.java_major_version();
            let (jdwp_major, jdwp_minor) = if major >= JAVA_9.java() {
                (i32::from(major), 0)
            } else {
                (1, i32::from(JAVA_8.java()))
            };
            let description = format!(
                "Ristretto Debug Wire Protocol (Reference Implementation) version {jdwp_major}.{jdwp_minor}\n\
                 JVM Debug Interface version {jdwp_major}.{jdwp_minor}\n\
                 JVM version {vm_version} (Ristretto VM)"
            );
            writer.write_string(&description);
            writer.write_i32(jdwp_major);
            writer.write_i32(jdwp_minor);
            writer.write_string(vm_version);
            writer.write_string("Ristretto VM");
            Ok(writer)
        }
        // 2: ClassesBySignature
        2 => {
            let sig = reader
                .read_string()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let classes = collect_loaded_classes(&session.vm).await;
            let matched: Vec<Arc<Class>> = classes
                .into_iter()
                .filter(|c| !c.is_primitive() && class_signature(c) == sig)
                .collect();
            writer.write_i32(i32::try_from(matched.len()).unwrap_or(0));
            for class in &matched {
                writer.write_u8(IdRegistry::type_tag_for(class));
                writer.write_id(session.ids.reference_type_id(class));
                writer.write_i32(JvmtiEnv::get_class_status(class));
            }
            Ok(writer)
        }
        // 3: AllClasses
        3 => {
            let classes: Vec<Arc<Class>> = collect_loaded_classes(&session.vm)
                .await
                .into_iter()
                .filter(|c| !c.is_primitive())
                .collect();
            writer.write_i32(i32::try_from(classes.len()).unwrap_or(0));
            for class in &classes {
                writer.write_u8(IdRegistry::type_tag_for(class));
                writer.write_id(session.ids.reference_type_id(class));
                writer.write_string(&class_signature(class));
                writer.write_i32(JvmtiEnv::get_class_status(class));
            }
            Ok(writer)
        }
        // 4: AllThreads
        4 => {
            let threads = session
                .env
                .get_all_threads()
                .await
                .map_err(map_jvmti_error)?;
            let mut ids = Vec::with_capacity(threads.len());
            for thread in threads {
                let obj = thread.java_object().await;
                if !obj.is_null() {
                    let is_virt = is_virtual_thread_object(&obj);
                    if !is_virt || session.include_virtual_threads {
                        ids.push(session.ids.thread_object_id(thread.id(), &obj));
                    }
                }
            }
            writer.write_i32(i32::try_from(ids.len()).unwrap_or(0));
            for id in ids {
                writer.write_id(id);
            }
            Ok(writer)
        }
        // 5: TopLevelThreadGroups
        5 => {
            let top_groups = collect_top_level_thread_groups(session).await;
            writer.write_i32(i32::try_from(top_groups.len()).unwrap_or(0));
            for gid in top_groups {
                writer.write_id(gid);
            }
            Ok(writer)
        }
        // 7: IDSizes
        7 => {
            writer.write_i32(ID_SIZE); // fieldIDSize
            writer.write_i32(ID_SIZE); // methodIDSize
            writer.write_i32(ID_SIZE); // objectIDSize
            writer.write_i32(ID_SIZE); // referenceTypeIDSize
            writer.write_i32(ID_SIZE); // frameIDSize
            Ok(writer)
        }
        // 8: Suspend
        8 => {
            session
                .env
                .suspend_all_threads()
                .await
                .map_err(map_jvmti_error)?;
            Ok(writer)
        }
        // 9: Resume
        9 => {
            session
                .env
                .resume_all_threads()
                .await
                .map_err(map_jvmti_error)?;
            Ok(writer)
        }
        // 11: CreateString
        11 => {
            let utf = reader
                .read_string()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let loader = session.vm.class_loader().read().await.clone();
            let string_class = loader
                .find_loaded(
                    ristretto_classfile::JavaStr::try_from_str("java/lang/String")
                        .map_err(|_| error_code::INTERNAL)?,
                )
                .await
                .ok_or(error_code::INTERNAL)?;
            let string_val = session
                .vm
                .string_factory()
                .create_utf8_async(string_class, session.vm.garbage_collector(), &utf)
                .await
                .map_err(|_| error_code::OUT_OF_MEMORY)?;
            let id = session.ids.object_id(&string_val);
            writer.write_id(id);
            Ok(writer)
        }
        // 12: Capabilities (7 booleans)
        12 => {
            writer.write_bool(true); // canWatchFieldModification
            writer.write_bool(true); // canWatchFieldAccess
            writer.write_bool(true); // canGetBytecodes
            writer.write_bool(true); // canGetSyntheticAttribute
            writer.write_bool(true); // canGetOwnedMonitorInfo
            writer.write_bool(true); // canGetCurrentContendedMonitor
            writer.write_bool(true); // canGetMonitorInfo
            Ok(writer)
        }
        // 13: ClassPaths
        13 => {
            let base_dir = std::env::current_dir()
                .map_or_else(|_| ".".to_owned(), |p| p.to_string_lossy().into_owned());
            writer.write_string(&base_dir);
            let cp_entries: Vec<String> = session
                .vm
                .configuration()
                .class_path()
                .iter()
                .map(|e| e.name().to_string_lossy().into_owned())
                .collect();
            writer.write_i32(i32::try_from(cp_entries.len()).unwrap_or(0));
            for entry in &cp_entries {
                writer.write_string(entry);
            }
            let boot_entries: Vec<String> = session
                .vm
                .configuration()
                .bootstrap_class_path()
                .iter()
                .map(|e| e.name().to_string_lossy().into_owned())
                .collect();
            writer.write_i32(i32::try_from(boot_entries.len()).unwrap_or(0));
            for entry in &boot_entries {
                writer.write_string(entry);
            }
            Ok(writer)
        }
        // 14: DisposeObjects
        14 => {
            let count = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            for _ in 0..count.max(0) {
                let obj_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
                let ref_cnt = reader
                    .read_i32()
                    .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
                let ref_cnt = u32::try_from(ref_cnt).unwrap_or(0);
                session.ids.dispose_object(obj_id, ref_cnt);
            }
            Ok(writer)
        }
        // 15: HoldEvents
        15 => {
            session.events.hold_events();
            Ok(writer)
        }
        // 17: CapabilitiesNew (32 booleans)
        17 => {
            let caps = [
                true,  // 1: canWatchFieldModification
                true,  // 2: canWatchFieldAccess
                true,  // 3: canGetBytecodes
                true,  // 4: canGetSyntheticAttribute
                true,  // 5: canGetOwnedMonitorInfo
                true,  // 6: canGetCurrentContendedMonitor
                true,  // 7: canGetMonitorInfo
                true,  // 8: canRedefineClasses
                false, // 9: canAddMethod
                false, // 10: canUnrestrictedlyRedefineClasses
                true,  // 11: canPopFrames
                true,  // 12: canUseInstanceFilters
                true,  // 13: canGetSourceDebugExtension
                true,  // 14: canRequestVMDeathEvent
                true,  // 15: canSetDefaultStratum
                true,  // 16: canGetInstanceInfo
                true,  // 17: canRequestMonitorEvents
                true,  // 18: canGetMonitorFrameInfo
                true,  // 19: canUseSourceNameFilters
                true,  // 20: canGetConstantPool
                true,  // 21: canForceEarlyReturn
                false, // 22..32 reserved
                false, false, false, false, false, false, false, false, false, false,
            ];
            for cap in caps {
                writer.write_bool(cap);
            }
            Ok(writer)
        }
        // 18: RedefineClasses
        18 => {
            let count = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let count = usize::try_from(count).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let mut definitions = Vec::with_capacity(count);
            for _ in 0..count {
                let ref_type_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
                let class = session
                    .ids
                    .get_class(ref_type_id)
                    .ok_or(error_code::INVALID_CLASS)?;
                let byte_len = reader
                    .read_i32()
                    .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
                let byte_len =
                    usize::try_from(byte_len).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
                let bytes = reader
                    .read_bytes(byte_len)
                    .map_err(|_| error_code::ILLEGAL_ARGUMENT)?
                    .to_vec();
                definitions.push((class, bytes));
            }
            session
                .env
                .redefine_classes(definitions)
                .map_err(map_jvmti_error)?;
            Ok(writer)
        }
        // 19: SetDefaultStratum
        19 => {
            let stratum = reader
                .read_string()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let value = if stratum.is_empty() {
                None
            } else {
                Some(stratum)
            };
            *session.default_stratum.write() = value;
            Ok(writer)
        }
        // 20: AllClassesWithGeneric
        20 => {
            let classes: Vec<Arc<Class>> = collect_loaded_classes(&session.vm)
                .await
                .into_iter()
                .filter(|c| !c.is_primitive())
                .collect();
            writer.write_i32(i32::try_from(classes.len()).unwrap_or(0));
            for class in &classes {
                let (sig, generic) = JvmtiEnv::get_class_signature(class);
                writer.write_u8(IdRegistry::type_tag_for(class));
                writer.write_id(session.ids.reference_type_id(class));
                writer.write_string(&sig);
                writer.write_string(generic.as_deref().unwrap_or(""));
                writer.write_i32(JvmtiEnv::get_class_status(class));
            }
            Ok(writer)
        }
        // 21: InstanceCounts
        21 => {
            let count = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let count = usize::try_from(count).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            for _ in 0..count {
                let ref_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
                let _ = session
                    .ids
                    .get_class(ref_id)
                    .ok_or(error_code::INVALID_CLASS)?;
            }
            writer.write_i32(i32::try_from(count).unwrap_or(0));
            for _ in 0..count {
                writer.write_i64(0);
            }
            Ok(writer)
        }
        // 22: AllModules
        22 => {
            let modules = session.vm.module_system().all_modules();
            let mut module_ids = Vec::new();
            for m in modules {
                if let Some(obj) = m.module_object
                    && !obj.is_null()
                {
                    module_ids.push(session.ids.object_id(&obj));
                }
            }
            if let Some(unnamed) = session.vm.module_system().boot_unnamed_module()
                && !unnamed.is_null()
            {
                let id = session.ids.object_id(&unnamed);
                if !module_ids.contains(&id) {
                    module_ids.push(id);
                }
            }
            writer.write_i32(i32::try_from(module_ids.len()).unwrap_or(0));
            for mid in module_ids {
                writer.write_id(mid);
            }
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}

// ---------------------------------------------------------------------------
// Set 2: ReferenceType
// ---------------------------------------------------------------------------

#[expect(clippy::too_many_lines)]
async fn handle_reference_type(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let ref_type_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let class = session
        .ids
        .get_class(ref_type_id)
        .ok_or(error_code::INVALID_CLASS)?;
    let mut writer = PacketWriter::new();

    match command {
        // 1: Signature
        1 => {
            writer.write_string(&class_signature(&class));
            Ok(writer)
        }
        // 2: ClassLoader
        2 => {
            let loader_id = if let Ok(Some(loader)) = class.class_loader()
                && loader.loader_type() != Some(ristretto_classloader::ClassLoaderType::Bootstrap)
                && let Some(obj) = loader.object().await
                && !obj.is_null()
            {
                session.ids.object_id(&obj)
            } else {
                0
            };
            writer.write_id(loader_id);
            Ok(writer)
        }
        // 3: Modifiers
        3 => {
            writer.write_i32(i32::from(JvmtiEnv::get_class_modifiers(&class)));
            Ok(writer)
        }
        // 4: Fields / 14: FieldsWithGeneric
        4 | 14 => {
            let with_generic = command == 14;
            let fields = JvmtiEnv::get_class_fields(&class);
            let cp = class.constant_pool();
            writer.write_i32(i32::try_from(fields.len()).unwrap_or(0));
            for field in &fields {
                let fid = session.ids.field_id(&class, field.name());
                writer.write_id(fid);
                writer.write_string(field.name());
                writer.write_string(&field.field_type().descriptor());
                if with_generic {
                    let generic = extract_generic_signature(field.attributes(), cp);
                    writer.write_string(generic.as_deref().unwrap_or(""));
                }
                writer.write_i32(i32::from(field.access_flags().bits()));
            }
            Ok(writer)
        }
        // 5: Methods / 15: MethodsWithGeneric
        5 | 15 => {
            let with_generic = command == 15;
            let methods = JvmtiEnv::get_class_methods(&class);
            let cp = class.constant_pool();
            writer.write_i32(i32::try_from(methods.len()).unwrap_or(0));
            for method in &methods {
                let mid = session.ids.method_id(&class, method);
                writer.write_id(mid);
                writer.write_string(method.name());
                writer.write_string(method.descriptor());
                if with_generic {
                    let generic = extract_generic_signature(method.attributes(), cp);
                    writer.write_string(generic.as_deref().unwrap_or(""));
                }
                writer.write_i32(i32::from(method.access_flags().bits()));
            }
            Ok(writer)
        }
        // 6: GetValues (static fields)
        6 => {
            let count = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let count = usize::try_from(count).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let mut field_ids = Vec::with_capacity(count);
            for _ in 0..count {
                field_ids.push(reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?);
            }
            writer.write_i32(i32::try_from(field_ids.len()).unwrap_or(0));
            for fid in field_ids {
                let fref = session
                    .ids
                    .get_field(fid)
                    .ok_or(error_code::INVALID_FIELDID)?;
                let field = fref
                    .class
                    .declared_field(&fref.name)
                    .map_err(|_| error_code::INVALID_FIELDID)?;
                let val = fref
                    .class
                    .static_value(&fref.name)
                    .map_err(|_| error_code::INVALID_FIELDID)?;
                write_tagged_value(&mut writer, Some(field.field_type()), &val, &session.ids);
            }
            Ok(writer)
        }
        // 7: SourceFile
        7 => {
            let source = JvmtiEnv::get_source_file_name(&class).map_err(map_jvmti_error)?;
            writer.write_string(&source);
            Ok(writer)
        }
        // 8: NestedTypes
        8 => {
            let cp = class.constant_pool();
            let loaded = collect_loaded_classes(&session.vm).await;
            let mut nested = Vec::new();
            for attr in &class.class_file().attributes {
                if let Attribute::InnerClasses { classes, .. } = attr {
                    for ic in classes {
                        if ic.outer_class_info_index != 0
                            && let Ok(outer_name) = cp.try_get_class(ic.outer_class_info_index)
                            && outer_name == class.java_name()
                            && let Ok(inner_name) = cp.try_get_class(ic.class_info_index)
                            && let Some(found) = loaded.iter().find(|c| c.java_name() == inner_name)
                        {
                            nested.push(found.clone());
                        }
                    }
                }
            }
            writer.write_i32(i32::try_from(nested.len()).unwrap_or(0));
            for inner in &nested {
                writer.write_u8(IdRegistry::type_tag_for(inner));
                writer.write_id(session.ids.reference_type_id(inner));
            }
            Ok(writer)
        }
        // 9: Status
        9 => {
            writer.write_i32(JvmtiEnv::get_class_status(&class));
            Ok(writer)
        }
        // 10: Interfaces
        10 => {
            let interfaces =
                JvmtiEnv::get_implemented_interfaces(&class).map_err(map_jvmti_error)?;
            writer.write_i32(i32::try_from(interfaces.len()).unwrap_or(0));
            for iface in &interfaces {
                writer.write_id(session.ids.reference_type_id(iface));
            }
            Ok(writer)
        }
        // 11: ClassObject
        11 => {
            let mirror = if let Ok(Some(existing)) = class.object() {
                existing
            } else {
                let helper = session.vm.new_debug_helper_thread();
                class
                    .to_object(&helper)
                    .await
                    .map_err(|_| error_code::INTERNAL)?
            };
            writer.write_id(session.ids.object_id(&mirror));
            Ok(writer)
        }
        // 12: SourceDebugExtension
        12 => {
            let ext = JvmtiEnv::get_source_debug_extension(&class).map_err(map_jvmti_error)?;
            writer.write_string(&ext);
            Ok(writer)
        }
        // 13: SignatureWithGeneric
        13 => {
            let (sig, generic) = JvmtiEnv::get_class_signature(&class);
            writer.write_string(&sig);
            writer.write_string(generic.as_deref().unwrap_or(""));
            Ok(writer)
        }
        // 16: Instances
        16 => {
            let max_instances = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            if max_instances < 0 {
                return Err(error_code::ILLEGAL_ARGUMENT);
            }
            writer.write_i32(0);
            Ok(writer)
        }
        // 17: ClassFileVersion
        17 => {
            let (minor, major) = JvmtiEnv::get_class_version_numbers(&class);
            writer.write_i32(i32::from(major));
            writer.write_i32(i32::from(minor));
            Ok(writer)
        }
        // 18: ConstantPool
        18 => {
            let (cp_count, bytes) = JvmtiEnv::get_constant_pool(&class).map_err(map_jvmti_error)?;
            writer.write_i32(i32::from(cp_count));
            writer.write_i32(i32::try_from(bytes.len()).unwrap_or(0));
            writer.write_bytes(&bytes);
            Ok(writer)
        }
        // 19: Module
        19 => {
            let module_id = if *session.vm.java_class_file_version() >= JAVA_9 {
                let module_obj = if let Ok(Some(mirror)) = class.object()
                    && let Ok(obj) = mirror.as_object_ref()
                    && let Ok(mod_val) = obj.value("module")
                    && !mod_val.is_null()
                {
                    Some(mod_val)
                } else {
                    session
                        .vm
                        .module_system()
                        .get_module_for_package(class.package())
                        .or_else(|| session.vm.module_system().boot_unnamed_module())
                };
                module_obj.map_or(0, |m| session.ids.object_id(&m))
            } else {
                0
            };
            writer.write_id(module_id);
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}

// ---------------------------------------------------------------------------
// Set 3: ClassType
// ---------------------------------------------------------------------------

#[expect(
    clippy::too_many_lines,
    reason = "JDWP ClassType command set handler covering Superclass, SetValues, InvokeMethod, and NewInstance"
)]
async fn handle_class_type(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let class_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let class = session
        .ids
        .get_class(class_id)
        .ok_or(error_code::INVALID_CLASS)?;
    let mut writer = PacketWriter::new();

    match command {
        // 1: Superclass
        1 => {
            let super_id = class
                .parent()
                .ok()
                .flatten()
                .map_or(0, |p| session.ids.reference_type_id(&p));
            writer.write_id(super_id);
            Ok(writer)
        }
        // 2: SetValues (static fields, untagged)
        2 => {
            let count = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let count = usize::try_from(count).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            for _ in 0..count {
                let fid = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
                let fref = session
                    .ids
                    .get_field(fid)
                    .ok_or(error_code::INVALID_FIELDID)?;
                let field = fref
                    .class
                    .declared_field(&fref.name)
                    .map_err(|_| error_code::INVALID_FIELDID)?;
                let val = read_untagged_value(reader, field.field_type(), &session.ids)?;
                fref.class
                    .set_static_value(&fref.name, val)
                    .map_err(|_| error_code::TYPE_MISMATCH)?;
            }
            Ok(writer)
        }
        // 3: InvokeMethod (static)
        3 => {
            let thread_obj_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let method_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let arguments = read_tagged_arguments(reader, &session.ids)?;
            let options = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;

            let mref = session
                .ids
                .get_method(method_id)
                .ok_or(error_code::INVALID_METHODID)?;
            let method = mref.resolve().ok_or(error_code::INVALID_METHODID)?;
            let target_class = mref.class.clone();
            let _ = class;

            let (ret, exc) = invoke_on_suspended_thread(
                session,
                thread_obj_id,
                target_class,
                method.clone(),
                arguments,
                (options & invoke_options::SINGLE_THREADED) != 0,
            )
            .await?;

            write_tagged_return_value(
                &mut writer,
                method.return_type(),
                ret.as_ref(),
                &session.ids,
            );
            write_exception_tagged_id(&mut writer, exc.as_ref(), &session.ids);
            Ok(writer)
        }
        // 4: NewInstance
        4 => {
            let thread_obj_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let method_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let ctor_args = read_tagged_arguments(reader, &session.ids)?;
            let options = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;

            let mref = session
                .ids
                .get_method(method_id)
                .ok_or(error_code::INVALID_METHODID)?;
            let method = mref.resolve().ok_or(error_code::INVALID_METHODID)?;

            let gc = session.vm.garbage_collector();
            let instance_obj = Object::new_in_async(gc, class.clone())
                .await
                .map_err(|_| error_code::OUT_OF_MEMORY)?;
            let instance_val = Value::try_from_object_async(gc, instance_obj)
                .await
                .map_err(|_| error_code::OUT_OF_MEMORY)?;

            let mut full_args = Vec::with_capacity(ctor_args.len() + 1);
            full_args.push(instance_val.clone());
            full_args.extend(ctor_args);

            let (_ret, exc) = invoke_on_suspended_thread(
                session,
                thread_obj_id,
                class,
                method,
                full_args,
                (options & invoke_options::SINGLE_THREADED) != 0,
            )
            .await?;

            if let Some(exception) = exc {
                writer.write_tagged_object_id(tag::OBJECT, 0);
                write_exception_tagged_id(&mut writer, Some(&exception), &session.ids);
            } else {
                writer.write_tagged_object_id(
                    IdRegistry::tag_for_object(&instance_val),
                    session.ids.object_id(&instance_val),
                );
                writer.write_tagged_object_id(tag::OBJECT, 0);
            }
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}

// ---------------------------------------------------------------------------
// Set 4: ArrayType
// ---------------------------------------------------------------------------

fn handle_array_type(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    if command != 1 {
        return Err(error_code::NOT_IMPLEMENTED);
    }
    let arr_type_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let length = reader
        .read_i32()
        .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let len = usize::try_from(length).map_err(|_| error_code::INVALID_LENGTH)?;
    let class = session
        .ids
        .get_class(arr_type_id)
        .ok_or(error_code::INVALID_CLASS)?;
    if !class.is_array() {
        return Err(error_code::INVALID_ARRAY);
    }
    let gc = session.vm.garbage_collector();
    let gc_obj = match class.name() {
        "[Z" => GcObject::try_new_primitive_array(gc, &BaseType::Boolean, len),
        "[B" => GcObject::try_new_primitive_array(gc, &BaseType::Byte, len),
        "[C" => GcObject::try_new_primitive_array(gc, &BaseType::Char, len),
        "[S" => GcObject::try_new_primitive_array(gc, &BaseType::Short, len),
        "[I" => GcObject::try_new_primitive_array(gc, &BaseType::Int, len),
        "[J" => GcObject::try_new_primitive_array(gc, &BaseType::Long, len),
        "[F" => GcObject::try_new_primitive_array(gc, &BaseType::Float, len),
        "[D" => GcObject::try_new_primitive_array(gc, &BaseType::Double, len),
        _ => GcObject::try_new_reference_array(gc, &class, len),
    }
    .map_err(|_| error_code::OUT_OF_MEMORY)?;
    let val = Value::Object(Some(gc_obj));
    let mut writer = PacketWriter::new();
    writer.write_tagged_object_id(tag::ARRAY, session.ids.object_id(&val));
    Ok(writer)
}

// ---------------------------------------------------------------------------
// Set 5: InterfaceType
// ---------------------------------------------------------------------------

async fn handle_interface_type(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    if command != 1 {
        return Err(error_code::NOT_IMPLEMENTED);
    }
    let _clazz = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let thread_obj_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let method_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let arguments = read_tagged_arguments(reader, &session.ids)?;
    let options = reader
        .read_i32()
        .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;

    let mref = session
        .ids
        .get_method(method_id)
        .ok_or(error_code::INVALID_METHODID)?;
    let method = mref.resolve().ok_or(error_code::INVALID_METHODID)?;

    let (ret, exc) = invoke_on_suspended_thread(
        session,
        thread_obj_id,
        mref.class,
        method.clone(),
        arguments,
        (options & invoke_options::SINGLE_THREADED) != 0,
    )
    .await?;

    let mut writer = PacketWriter::new();
    write_tagged_return_value(
        &mut writer,
        method.return_type(),
        ret.as_ref(),
        &session.ids,
    );
    write_exception_tagged_id(&mut writer, exc.as_ref(), &session.ids);
    Ok(writer)
}

// ---------------------------------------------------------------------------
// Set 6: Method
// ---------------------------------------------------------------------------

fn handle_method(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let ref_type_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let method_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let class = session
        .ids
        .get_class(ref_type_id)
        .ok_or(error_code::INVALID_CLASS)?;
    let mref = session
        .ids
        .get_method(method_id)
        .ok_or(error_code::INVALID_METHODID)?;
    let method = mref.resolve().ok_or(error_code::INVALID_METHODID)?;
    let mut writer = PacketWriter::new();

    match command {
        // 1: LineTable
        1 => {
            if method.is_native() {
                return Err(error_code::NATIVE_METHOD);
            }
            let lines = JvmtiEnv::get_line_number_table(&method).map_err(map_jvmti_error)?;
            let code_end = method.instruction_offset(method.code().len()).unwrap_or(0);
            let start = 0i64;
            let end = i64::try_from(code_end).unwrap_or(0);
            writer.write_i64(start);
            writer.write_i64(end);
            writer.write_i32(i32::try_from(lines.len()).unwrap_or(0));
            for (bci, line) in lines {
                writer.write_i64(i64::try_from(bci).unwrap_or(0));
                writer.write_i32(i32::try_from(line).unwrap_or(0));
            }
            Ok(writer)
        }
        // 2: VariableTable / 5: VariableTableWithGeneric
        2 | 5 => {
            let with_generic = command == 5;
            if method.is_native() {
                return Err(error_code::NATIVE_METHOD);
            }
            let entries =
                JvmtiEnv::get_local_variable_table(&class, &method).map_err(map_jvmti_error)?;
            let mut arg_slots: i32 = i32::from(!method.is_static());
            for param in method.parameters() {
                arg_slots += match param {
                    FieldType::Base(BaseType::Long | BaseType::Double) => 2,
                    _ => 1,
                };
            }
            writer.write_i32(arg_slots);
            writer.write_i32(i32::try_from(entries.len()).unwrap_or(0));
            for entry in entries {
                writer.write_u64(entry.start_location);
                writer.write_string(&entry.name);
                writer.write_string(&entry.signature);
                if with_generic {
                    writer.write_string(entry.generic_signature.as_deref().unwrap_or(""));
                }
                writer.write_u32(u32::try_from(entry.length).unwrap_or(0));
                writer.write_u32(u32::try_from(entry.slot).unwrap_or(0));
            }
            Ok(writer)
        }
        // 3: Bytecodes
        3 => {
            let bytes = JvmtiEnv::get_bytecodes(&method).map_err(map_jvmti_error)?;
            writer.write_i32(i32::try_from(bytes.len()).unwrap_or(0));
            writer.write_bytes(&bytes);
            Ok(writer)
        }
        // 4: IsObsolete
        4 => {
            writer.write_bool(false);
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}

// ---------------------------------------------------------------------------
// Set 9: ObjectReference
// ---------------------------------------------------------------------------

#[expect(clippy::too_many_lines)]
async fn handle_object_reference(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let object_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let mut writer = PacketWriter::new();

    if command == 9 {
        // IsCollected
        writer.write_bool(object_id == 0 || session.ids.get_object(object_id).is_none());
        return Ok(writer);
    }

    if object_id == 0 {
        return Err(error_code::INVALID_OBJECT);
    }
    let object_val = session
        .ids
        .get_object(object_id)
        .ok_or(error_code::INVALID_OBJECT)?;
    let Value::Object(Some(gc_obj)) = &object_val else {
        return Err(error_code::INVALID_OBJECT);
    };

    match command {
        // 1: ReferenceType
        1 => {
            let class = if let Ok(cls) = gc_obj.object_class() {
                cls
            } else {
                let class_name = gc_obj
                    .class_name()
                    .map_err(|_| error_code::INVALID_OBJECT)?;
                let helper = session.vm.new_debug_helper_thread();
                helper
                    .class(&class_name)
                    .await
                    .map_err(|_| error_code::INVALID_OBJECT)?
            };
            writer.write_u8(IdRegistry::type_tag_for(&class));
            writer.write_id(session.ids.reference_type_id(&class));
            Ok(writer)
        }
        // 2: GetValues
        2 => {
            let count = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let count = usize::try_from(count).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let mut field_ids = Vec::with_capacity(count);
            for _ in 0..count {
                field_ids.push(reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?);
            }
            writer.write_i32(i32::try_from(field_ids.len()).unwrap_or(0));
            for fid in field_ids {
                let fref = session
                    .ids
                    .get_field(fid)
                    .ok_or(error_code::INVALID_FIELDID)?;
                let field = fref
                    .class
                    .declared_field(&fref.name)
                    .map_err(|_| error_code::INVALID_FIELDID)?;
                let val = if field
                    .access_flags()
                    .contains(ristretto_classfile::FieldAccessFlags::STATIC)
                {
                    fref.class
                        .static_value(&fref.name)
                        .map_err(|_| error_code::INVALID_FIELDID)?
                } else {
                    let view = gc_obj
                        .as_object_view()
                        .map_err(|_| error_code::INVALID_OBJECT)?;
                    view.value(&fref.name)
                        .map_err(|_| error_code::INVALID_FIELDID)?
                };
                write_tagged_value(&mut writer, Some(field.field_type()), &val, &session.ids);
            }
            Ok(writer)
        }
        // 3: SetValues (untagged)
        3 => {
            let count = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let count = usize::try_from(count).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            for _ in 0..count {
                let fid = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
                let fref = session
                    .ids
                    .get_field(fid)
                    .ok_or(error_code::INVALID_FIELDID)?;
                let field = fref
                    .class
                    .declared_field(&fref.name)
                    .map_err(|_| error_code::INVALID_FIELDID)?;
                let val = read_untagged_value(reader, field.field_type(), &session.ids)?;
                if field
                    .access_flags()
                    .contains(ristretto_classfile::FieldAccessFlags::STATIC)
                {
                    fref.class
                        .set_static_value(&fref.name, val)
                        .map_err(|_| error_code::TYPE_MISMATCH)?;
                } else {
                    let mut obj_mut = gc_obj
                        .as_reference_mut()
                        .map_err(|_| error_code::INVALID_OBJECT)?;
                    obj_mut
                        .as_object_mut()
                        .map_err(|_| error_code::INVALID_OBJECT)?
                        .set_value(&fref.name, val)
                        .map_err(|_| error_code::TYPE_MISMATCH)?;
                }
            }
            Ok(writer)
        }
        // 5: MonitorInfo
        5 => {
            let mut owner_id = 0u64;
            let mut entry_count = 0i32;
            let mut waiters = Vec::new();
            if let Some(mon_id) = ristretto_intrinsics::get_monitor_id(gc_obj) {
                let threads = session
                    .env
                    .get_all_threads()
                    .await
                    .map_err(map_jvmti_error)?;
                for thread in threads {
                    let held = ristretto_types::Thread::held_monitors(&*thread);
                    let count_for_mon = held.iter().filter(|(mid, _, _)| *mid == mon_id).count();
                    if count_for_mon > 0 {
                        let tobj = thread.java_object().await;
                        owner_id = session.ids.thread_object_id(thread.id(), &tobj);
                        entry_count = i32::try_from(count_for_mon).unwrap_or(1);
                    }
                    if let Some(wait_info) = thread.metrics.waiting_monitor()
                        && wait_info.monitor_id == mon_id
                    {
                        let tobj = thread.java_object().await;
                        waiters.push(session.ids.thread_object_id(thread.id(), &tobj));
                    }
                }
            }
            writer.write_id(owner_id);
            writer.write_i32(entry_count);
            writer.write_i32(i32::try_from(waiters.len()).unwrap_or(0));
            for wid in waiters {
                writer.write_id(wid);
            }
            Ok(writer)
        }
        // 6: InvokeMethod (instance)
        6 => {
            let thread_obj_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let clazz_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let method_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let args = read_tagged_arguments(reader, &session.ids)?;
            let options = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;

            let decl_class = session
                .ids
                .get_class(clazz_id)
                .ok_or(error_code::INVALID_CLASS)?;
            let mref = session
                .ids
                .get_method(method_id)
                .ok_or(error_code::INVALID_METHODID)?;
            let base_method = mref.resolve().ok_or(error_code::INVALID_METHODID)?;

            let (target_class, target_method) = if (options & invoke_options::NONVIRTUAL) != 0
                || base_method.is_private()
                || base_method.is_static()
                || base_method.name() == "<init>"
            {
                (mref.class.clone(), base_method)
            } else {
                let receiver_class = gc_obj
                    .object_class()
                    .map_err(|_| error_code::INVALID_OBJECT)?;
                if let Ok(resolved) = decl_class.resolve_method(&mref.name, &mref.descriptor)
                    && let Ok(selected) = receiver_class.select_concrete_method(&resolved)
                {
                    (selected.declaring_class, selected.method)
                } else {
                    (mref.class.clone(), base_method)
                }
            };

            let mut full_args = Vec::with_capacity(args.len() + 1);
            if !target_method.is_static() {
                full_args.push(object_val.clone());
            }
            full_args.extend(args);

            let (ret, exc) = invoke_on_suspended_thread(
                session,
                thread_obj_id,
                target_class,
                target_method.clone(),
                full_args,
                (options & invoke_options::SINGLE_THREADED) != 0,
            )
            .await?;

            write_tagged_return_value(
                &mut writer,
                target_method.return_type(),
                ret.as_ref(),
                &session.ids,
            );
            write_exception_tagged_id(&mut writer, exc.as_ref(), &session.ids);
            Ok(writer)
        }
        // 7: DisableCollection
        7 => {
            let _ = session.ids.disable_collection(object_id);
            Ok(writer)
        }
        // 8: EnableCollection
        8 => {
            let _ = session.ids.enable_collection(object_id);
            Ok(writer)
        }
        // 10: ReferringObjects
        10 => {
            let max_referrers = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            if max_referrers < 0 {
                return Err(error_code::ILLEGAL_ARGUMENT);
            }
            writer.write_i32(0);
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}

// ---------------------------------------------------------------------------
// Set 10: StringReference
// ---------------------------------------------------------------------------

fn handle_string_reference(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    if command != 1 {
        return Err(error_code::NOT_IMPLEMENTED);
    }
    let string_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let val = session
        .ids
        .get_object(string_id)
        .ok_or(error_code::INVALID_STRING)?;
    let text = val.as_string().map_err(|_| error_code::INVALID_STRING)?;
    let mut writer = PacketWriter::new();
    writer.write_string(&text);
    Ok(writer)
}

// ---------------------------------------------------------------------------
// Set 11: ThreadReference
// ---------------------------------------------------------------------------

#[expect(clippy::too_many_lines)]
async fn handle_thread_reference(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let thread_obj_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let thread_val = session
        .ids
        .get_object(thread_obj_id)
        .ok_or(error_code::INVALID_THREAD)?;
    if thread_val.is_null() {
        return Err(error_code::INVALID_THREAD);
    }
    let mut writer = PacketWriter::new();

    match command {
        // 1: Name
        1 => {
            let name = if let Some(tid) = session.ids.thread_id_for_object_id(thread_obj_id)
                && let Ok(info) = session.env.get_thread_info(tid).await
            {
                info.name
            } else {
                thread_val
                    .as_object_ref()
                    .ok()
                    .and_then(|o| o.value("name").ok())
                    .and_then(|v| v.as_string().ok())
                    .unwrap_or_default()
            };
            writer.write_string(&name);
            Ok(writer)
        }
        // 2: Suspend
        2 => {
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            session
                .vm
                .jvmti_manager()
                .thread_state(tid)
                .increment_suspend();
            Ok(writer)
        }
        // 3: Resume
        3 => {
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            session
                .vm
                .jvmti_manager()
                .thread_state(tid)
                .decrement_suspend();
            Ok(writer)
        }
        // 4: Status
        4 => {
            let Some(tid) = session.ids.thread_id_for_object_id(thread_obj_id) else {
                writer.write_i32(thread_status::ZOMBIE);
                writer.write_i32(0);
                return Ok(writer);
            };
            let jvmti_state = session
                .env
                .get_thread_state(tid)
                .await
                .unwrap_or(JVMTI_THREAD_STATE_TERMINATED);
            let status = if (jvmti_state & JVMTI_THREAD_STATE_TERMINATED) != 0 {
                thread_status::ZOMBIE
            } else if (jvmti_state & JVMTI_THREAD_STATE_BLOCKED_ON_MONITOR_ENTER) != 0 {
                thread_status::MONITOR
            } else if (jvmti_state
                & (JVMTI_THREAD_STATE_WAITING
                    | JVMTI_THREAD_STATE_WAITING_INDEFINITELY
                    | JVMTI_THREAD_STATE_WAITING_WITH_TIMEOUT))
                != 0
            {
                thread_status::WAIT
            } else {
                let _ = JVMTI_THREAD_STATE_RUNNABLE;
                thread_status::RUNNING
            };
            let susp = if session
                .vm
                .jvmti_manager()
                .try_thread_state(tid)
                .is_some_and(|ts| ts.suspend_count() > 0)
            {
                suspend_status::SUSPENDED
            } else {
                0
            };
            writer.write_i32(status);
            writer.write_i32(susp);
            Ok(writer)
        }
        // 5: ThreadGroup
        5 => {
            let group_id = read_thread_group_value(&thread_val)
                .map_or(0, |group| session.ids.object_id(&group));
            writer.write_id(group_id);
            Ok(writer)
        }
        // 6: Frames
        6 => {
            let start_frame = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let length = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            let ts = session.vm.jvmti_manager().thread_state(tid);
            if ts.suspend_count() == 0 {
                return Err(error_code::THREAD_NOT_SUSPENDED);
            }
            let start = usize::try_from(start_frame).map_err(|_| error_code::INVALID_INDEX)?;
            let max_frames = if length < 0 {
                usize::MAX
            } else {
                usize::try_from(length).unwrap_or(0)
            };
            let frames = session
                .env
                .get_stack_trace(tid, start, max_frames)
                .await
                .map_err(map_jvmti_error)?;
            let generation = ts.frame_generation();
            writer.write_i32(i32::try_from(frames.len()).unwrap_or(0));
            for (offset, frame) in frames.iter().enumerate() {
                let fid = session.ids.frame_id(tid, start + offset, generation);
                let loc = session
                    .ids
                    .location(&frame.class, &frame.method, frame.location);
                writer.write_id(fid);
                writer.write_location(&loc);
            }
            Ok(writer)
        }
        // 7: FrameCount
        7 => {
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            let ts = session.vm.jvmti_manager().thread_state(tid);
            if ts.suspend_count() == 0 {
                return Err(error_code::THREAD_NOT_SUSPENDED);
            }
            let count = session
                .env
                .get_frame_count(tid)
                .await
                .map_err(map_jvmti_error)?;
            writer.write_i32(i32::try_from(count).unwrap_or(0));
            Ok(writer)
        }
        // 8: OwnedMonitors
        8 => {
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            let monitors = session
                .env
                .get_owned_monitor_info(tid)
                .await
                .map_err(map_jvmti_error)?;
            writer.write_i32(i32::try_from(monitors.len()).unwrap_or(0));
            for (_, obj, _) in monitors {
                writer.write_tagged_object_id(
                    IdRegistry::tag_for_object(&obj),
                    session.ids.object_id(&obj),
                );
            }
            Ok(writer)
        }
        // 9: CurrentContendedMonitor
        9 => {
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            let mon = session
                .env
                .get_current_contended_monitor(tid)
                .await
                .map_err(map_jvmti_error)?;
            match mon {
                Some(obj) => writer.write_tagged_object_id(
                    IdRegistry::tag_for_object(&obj),
                    session.ids.object_id(&obj),
                ),
                None => writer.write_tagged_object_id(tag::OBJECT, 0),
            }
            Ok(writer)
        }
        // 10: Stop
        10 => {
            let throwable_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let throwable = session
                .ids
                .get_object(throwable_id)
                .ok_or(error_code::INVALID_OBJECT)?;
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            session
                .env
                .stop_thread(tid, throwable)
                .await
                .map_err(map_jvmti_error)?;
            Ok(writer)
        }
        // 11: Interrupt
        11 => {
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            session
                .env
                .interrupt_thread(tid)
                .await
                .map_err(map_jvmti_error)?;
            Ok(writer)
        }
        // 12: SuspendCount
        12 => {
            let count = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .and_then(|tid| session.vm.jvmti_manager().try_thread_state(tid))
                .map_or(0, |ts| i32::try_from(ts.suspend_count()).unwrap_or(0));
            writer.write_i32(count);
            Ok(writer)
        }
        // 13: OwnedMonitorsStackDepthInfo
        13 => {
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            let monitors = session
                .env
                .get_owned_monitor_info(tid)
                .await
                .map_err(map_jvmti_error)?;
            writer.write_i32(i32::try_from(monitors.len()).unwrap_or(0));
            for (_, obj, depth) in monitors {
                writer.write_tagged_object_id(
                    IdRegistry::tag_for_object(&obj),
                    session.ids.object_id(&obj),
                );
                writer.write_i32(depth);
            }
            Ok(writer)
        }
        // 14: ForceEarlyReturn
        14 => {
            let (val_tag, val) = read_tagged_value(reader, &session.ids)?;
            let tid = session
                .ids
                .thread_id_for_object_id(thread_obj_id)
                .ok_or(error_code::INVALID_THREAD)?;
            let ret_val = if val_tag == tag::VOID {
                None
            } else {
                Some(val)
            };
            session
                .env
                .force_early_return(tid, ret_val)
                .await
                .map_err(map_jvmti_error)?;
            Ok(writer)
        }
        // 15: IsVirtual
        15 => {
            writer.write_bool(is_virtual_thread_object(&thread_val));
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}

// ---------------------------------------------------------------------------
// Set 12: ThreadGroupReference
// ---------------------------------------------------------------------------

#[expect(
    clippy::too_many_lines,
    reason = "JDWP ThreadGroupReference command set handler scanning live threads and subgroups"
)]
async fn handle_thread_group_reference(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let group_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let group_val = session
        .ids
        .get_object(group_id)
        .ok_or(error_code::INVALID_THREAD_GROUP)?;
    if group_val.is_null() {
        return Err(error_code::INVALID_THREAD_GROUP);
    }
    let mut writer = PacketWriter::new();

    match command {
        // 1: Name
        1 => {
            let name = group_val
                .as_object_ref()
                .ok()
                .and_then(|o| o.value("name").ok())
                .and_then(|v| v.as_string().ok())
                .unwrap_or_default();
            writer.write_string(&name);
            Ok(writer)
        }
        // 2: Parent
        2 => {
            let parent_id = group_val
                .as_object_ref()
                .ok()
                .and_then(|o| o.value("parent").ok())
                .filter(|v| !v.is_null())
                .map_or(0, |p| session.ids.object_id(&p));
            writer.write_id(parent_id);
            Ok(writer)
        }
        // 3: Children
        3 => {
            let mut child_threads = Vec::new();
            let mut child_groups = Vec::new();
            let mut seen_groups = AHashSet::new();

            // Scan live threads so threads attached directly via bootstrap (e.g. primordial "main")
            // always appear under their ThreadGroup even if ThreadGroup.add() was bypassed.
            let threads = session
                .env
                .get_all_threads()
                .await
                .map_err(map_jvmti_error)?;
            for thread in threads {
                let tobj = thread.java_object().await;
                if tobj.is_null() {
                    continue;
                }
                if let Some(tgroup) = read_thread_group_value(&tobj) {
                    let tgroup_id = session.ids.object_id(&tgroup);
                    if tgroup_id == group_id {
                        child_threads.push(session.ids.thread_object_id(thread.id(), &tobj));
                    }
                    // Walk up group hierarchy to discover child subgroups whose parent == group_id.
                    let mut cur = Some(tgroup);
                    while let Some(g) = cur {
                        let parent = g
                            .as_object_ref()
                            .ok()
                            .and_then(|o| o.value("parent").ok())
                            .filter(|v| !v.is_null());
                        if let Some(p) = &parent
                            && session.ids.object_id(p) == group_id
                        {
                            let gid = session.ids.object_id(&g);
                            if seen_groups.insert(gid) {
                                child_groups.push(gid);
                            }
                        }
                        cur = parent;
                    }
                }
            }

            // Also inspect ThreadGroup.groups array if populated by Java code.
            if let Ok(obj) = group_val.as_object_ref()
                && let Ok(Value::Object(Some(groups_arr))) = obj.value("groups")
                && let Some(len) = groups_arr.array_len()
            {
                let ngroups = obj
                    .value("ngroups")
                    .and_then(|v| v.as_i32())
                    .ok()
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(len)
                    .min(len);
                for idx in 0..ngroups {
                    if let Ok(gval) = groups_arr.array_get_ordered(idx, Ordering::Relaxed)
                        && !gval.is_null()
                    {
                        let gid = session.ids.object_id(&gval);
                        if seen_groups.insert(gid) {
                            child_groups.push(gid);
                        }
                    }
                }
            }

            writer.write_i32(i32::try_from(child_threads.len()).unwrap_or(0));
            for tid in child_threads {
                writer.write_id(tid);
            }
            writer.write_i32(i32::try_from(child_groups.len()).unwrap_or(0));
            for gid in child_groups {
                writer.write_id(gid);
            }
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}

// ---------------------------------------------------------------------------
// Set 13: ArrayReference
// ---------------------------------------------------------------------------

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "JVM primitive array narrowing for JDWP arrayregion wire format"
)]
fn handle_array_reference(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let array_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let array_val = session
        .ids
        .get_object(array_id)
        .ok_or(error_code::INVALID_ARRAY)?;
    let Value::Object(Some(gc_obj)) = &array_val else {
        return Err(error_code::INVALID_ARRAY);
    };
    let arr_len = gc_obj.array_len().ok_or(error_code::INVALID_ARRAY)?;
    let arr_class_name = gc_obj.class_name().map_err(|_| error_code::INVALID_ARRAY)?;
    let comp_tag = array_component_tag(&arr_class_name);
    let mut writer = PacketWriter::new();

    match command {
        // 1: Length
        1 => {
            writer.write_i32(i32::try_from(arr_len).unwrap_or(0));
            Ok(writer)
        }
        // 2: GetValues (arrayregion)
        2 => {
            let first_index = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let length = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let first = usize::try_from(first_index).map_err(|_| error_code::INVALID_INDEX)?;
            let len = usize::try_from(length).map_err(|_| error_code::INVALID_LENGTH)?;
            let end = first.checked_add(len).ok_or(error_code::INVALID_LENGTH)?;
            if end > arr_len {
                return Err(error_code::INVALID_INDEX);
            }
            writer.write_u8(comp_tag);
            writer.write_i32(length);
            for idx in first..end {
                let elem = gc_obj
                    .array_get_ordered(idx, Ordering::Relaxed)
                    .map_err(|_| error_code::INVALID_INDEX)?;
                if tag::is_primitive(comp_tag) {
                    match comp_tag {
                        tag::BOOLEAN => {
                            let v = elem.as_i32().unwrap_or(0) != 0;
                            writer.write_bool(v);
                        }
                        tag::BYTE => {
                            let v = elem.as_i32().unwrap_or(0) as i8;
                            writer.write_i8(v);
                        }
                        tag::CHAR => {
                            let v = elem.as_i32().unwrap_or(0) as u16;
                            writer.write_u16(v);
                        }
                        tag::SHORT => {
                            let v = elem.as_i32().unwrap_or(0) as i16;
                            writer.write_i16(v);
                        }
                        tag::INT => {
                            writer.write_i32(elem.as_i32().unwrap_or(0));
                        }
                        tag::LONG => {
                            writer.write_i64(elem.as_i64().unwrap_or(0));
                        }
                        tag::FLOAT => {
                            writer.write_f32(elem.as_f32().unwrap_or(0.0));
                        }
                        tag::DOUBLE => {
                            writer.write_f64(elem.as_f64().unwrap_or(0.0));
                        }
                        _ => {}
                    }
                } else {
                    writer.write_tagged_object_id(
                        IdRegistry::tag_for_object(&elem),
                        session.ids.object_id(&elem),
                    );
                }
            }
            Ok(writer)
        }
        // 3: SetValues (untagged)
        3 => {
            let first_index = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let length = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let first = usize::try_from(first_index).map_err(|_| error_code::INVALID_INDEX)?;
            let len = usize::try_from(length).map_err(|_| error_code::INVALID_LENGTH)?;
            let end = first.checked_add(len).ok_or(error_code::INVALID_LENGTH)?;
            if end > arr_len {
                return Err(error_code::INVALID_INDEX);
            }
            for idx in first..end {
                let val = read_untagged_by_tag(reader, comp_tag, &session.ids)?;
                gc_obj
                    .array_set_ordered(idx, val, Ordering::Relaxed)
                    .map_err(|_| error_code::TYPE_MISMATCH)?;
            }
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}

// ---------------------------------------------------------------------------
// Set 14: ClassLoaderReference
// ---------------------------------------------------------------------------

async fn handle_class_loader_reference(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    if command != 1 {
        return Err(error_code::NOT_IMPLEMENTED);
    }
    let loader_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let loader_val = if loader_id == 0 {
        None
    } else {
        Some(
            session
                .ids
                .get_object(loader_id)
                .ok_or(error_code::INVALID_CLASS_LOADER)?,
        )
    };
    let classes = session
        .env
        .get_class_loader_classes(loader_val.as_ref())
        .await
        .map_err(map_jvmti_error)?;
    let mut writer = PacketWriter::new();
    writer.write_i32(i32::try_from(classes.len()).unwrap_or(0));
    for class in &classes {
        writer.write_u8(IdRegistry::type_tag_for(class));
        writer.write_id(session.ids.reference_type_id(class));
    }
    Ok(writer)
}

// ---------------------------------------------------------------------------
// Set 15: EventRequest
// ---------------------------------------------------------------------------

#[expect(clippy::too_many_lines)]
async fn handle_event_request(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let mut writer = PacketWriter::new();
    let jvmti = session.vm.jvmti_manager();

    match command {
        // 1: Set
        1 => {
            let kind = reader.read_u8().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let policy = reader.read_u8().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let mod_count = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let mod_count = usize::try_from(mod_count).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let mut modifiers = Vec::with_capacity(mod_count);
            for _ in 0..mod_count {
                modifiers
                    .push(EventModifier::read(reader).map_err(|_| error_code::ILLEGAL_ARGUMENT)?);
            }

            let mut breakpoint_key = None;
            let mut field_watch_key = None;
            let mut step_thread_id = None;

            match kind {
                event_kind::BREAKPOINT => {
                    let loc = modifiers.iter().find_map(|m| match m {
                        EventModifier::LocationOnly(loc) => Some(*loc),
                        _ => None,
                    });
                    let Some(loc) = loc else {
                        return Err(error_code::INVALID_LOCATION);
                    };
                    let class = session
                        .ids
                        .get_class(loc.class_id)
                        .ok_or(error_code::INVALID_CLASS)?;
                    let mref = session
                        .ids
                        .get_method(loc.method_id)
                        .ok_or(error_code::INVALID_METHODID)?;
                    let method = mref.resolve().ok_or(error_code::INVALID_METHODID)?;
                    let bci =
                        usize::try_from(loc.index).map_err(|_| error_code::INVALID_LOCATION)?;
                    if method.is_native() || method.instruction_index(bci).is_none() {
                        return Err(error_code::INVALID_LOCATION);
                    }
                    let key = BreakpointKey::new(&class, &method, bci);
                    jvmti.add_breakpoint_ref(key.clone());
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::Breakpoint, None)
                        .map_err(map_jvmti_error)?;
                    breakpoint_key = Some(key);
                }
                event_kind::SINGLE_STEP => {
                    let step_mod = modifiers.iter().find_map(|m| match m {
                        EventModifier::Step {
                            thread_object_id,
                            size,
                            depth,
                        } => Some((*thread_object_id, *size, *depth)),
                        _ => None,
                    });
                    let Some((thread_obj_id, size, depth)) = step_mod else {
                        return Err(error_code::ILLEGAL_ARGUMENT);
                    };
                    let (step_size, step_depth) =
                        parse_jdwp_step(size, depth).ok_or(error_code::ILLEGAL_ARGUMENT)?;
                    let tid = session
                        .ids
                        .thread_id_for_object_id(thread_obj_id)
                        .ok_or(error_code::INVALID_THREAD)?;
                    session
                        .env
                        .set_step_request(tid, step_size, step_depth)
                        .await
                        .map_err(map_jvmti_error)?;
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::SingleStep, Some(tid))
                        .map_err(map_jvmti_error)?;
                    step_thread_id = Some(tid);
                }
                event_kind::FIELD_ACCESS => {
                    let field_mod = modifiers.iter().find_map(|m| match m {
                        EventModifier::FieldOnly {
                            declaring,
                            field_id,
                        } => Some((*declaring, *field_id)),
                        _ => None,
                    });
                    let Some((_declaring, field_id)) = field_mod else {
                        return Err(error_code::INVALID_FIELDID);
                    };
                    let fref = session
                        .ids
                        .get_field(field_id)
                        .ok_or(error_code::INVALID_FIELDID)?;
                    let key = FieldWatchKey::new(fref.class.name(), &fref.name);
                    jvmti.add_field_access_watch_ref(key.clone());
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::FieldAccess, None)
                        .map_err(map_jvmti_error)?;
                    field_watch_key = Some((false, key));
                }
                event_kind::FIELD_MODIFICATION => {
                    let field_mod = modifiers.iter().find_map(|m| match m {
                        EventModifier::FieldOnly {
                            declaring,
                            field_id,
                        } => Some((*declaring, *field_id)),
                        _ => None,
                    });
                    let Some((_declaring, field_id)) = field_mod else {
                        return Err(error_code::INVALID_FIELDID);
                    };
                    let fref = session
                        .ids
                        .get_field(field_id)
                        .ok_or(error_code::INVALID_FIELDID)?;
                    let key = FieldWatchKey::new(fref.class.name(), &fref.name);
                    jvmti.add_field_modification_watch_ref(key.clone());
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::FieldModification, None)
                        .map_err(map_jvmti_error)?;
                    field_watch_key = Some((true, key));
                }
                event_kind::CLASS_PREPARE => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::ClassPrepare, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::CLASS_LOAD => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::ClassLoad, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::EXCEPTION => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::Exception, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::EXCEPTION_CATCH => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::ExceptionCatch, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::METHOD_ENTRY => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::MethodEntry, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::METHOD_EXIT | event_kind::METHOD_EXIT_WITH_RETURN_VALUE => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::MethodExit, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::THREAD_START => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::ThreadStart, None)
                        .map_err(map_jvmti_error)?;
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::VirtualThreadStart, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::THREAD_DEATH => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::ThreadEnd, None)
                        .map_err(map_jvmti_error)?;
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::VirtualThreadEnd, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::VM_DEATH => {
                    session
                        .env
                        .set_event_notification_mode(true, JvmtiEvent::VmDeath, None)
                        .map_err(map_jvmti_error)?;
                }
                event_kind::CLASS_UNLOAD
                | event_kind::MONITOR_CONTENDED_ENTER
                | event_kind::MONITOR_CONTENDED_ENTERED
                | event_kind::MONITOR_WAIT
                | event_kind::MONITOR_WAITED => {}
                _ => return Err(error_code::INVALID_EVENT_TYPE),
            }

            let req_id = session.events.insert_request(
                kind,
                policy,
                modifiers,
                breakpoint_key,
                field_watch_key,
                step_thread_id,
            )?;
            writer.write_i32(req_id);
            Ok(writer)
        }
        // 2: Clear
        2 => {
            let _event_kind = reader.read_u8().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let req_id = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let _ = session.events.clear_request(req_id, jvmti);
            Ok(writer)
        }
        // 3: ClearAllBreakpoints
        3 => {
            session.events.clear_all_breakpoints(jvmti);
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}

// ---------------------------------------------------------------------------
// Set 16: StackFrame
// ---------------------------------------------------------------------------

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    reason = "JVM integer narrowing and full JDWP StackFrame command set dispatch"
)]
async fn handle_stack_frame(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let thread_obj_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let frame_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let tid = session
        .ids
        .thread_id_for_object_id(thread_obj_id)
        .ok_or(error_code::INVALID_THREAD)?;
    let fref = session
        .ids
        .get_frame(frame_id)
        .ok_or(error_code::INVALID_FRAMEID)?;
    let ts = session.vm.jvmti_manager().thread_state(tid);
    if fref.thread_id != tid || fref.generation != ts.frame_generation() {
        return Err(error_code::INVALID_FRAMEID);
    }
    let mut writer = PacketWriter::new();

    match command {
        // 1: GetValues
        1 => {
            let slots = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let slots = usize::try_from(slots).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let mut requests = Vec::with_capacity(slots);
            for _ in 0..slots {
                let slot = reader
                    .read_i32()
                    .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
                let sigbyte = reader.read_u8().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
                requests.push((slot, sigbyte));
            }
            writer.write_i32(i32::try_from(requests.len()).unwrap_or(0));
            for (slot, sigbyte) in requests {
                let slot_idx = usize::try_from(slot).map_err(|_| error_code::INVALID_SLOT)?;
                let val = session
                    .env
                    .get_local_value(tid, fref.depth, slot_idx)
                    .await
                    .map_err(map_jvmti_error)?;
                match sigbyte {
                    tag::BOOLEAN => {
                        writer.write_u8(tag::BOOLEAN);
                        writer.write_bool(val.as_i32().unwrap_or(0) != 0);
                    }
                    tag::BYTE => {
                        writer.write_u8(tag::BYTE);
                        writer.write_i8(val.as_i32().unwrap_or(0) as i8);
                    }
                    tag::CHAR => {
                        writer.write_u8(tag::CHAR);
                        writer.write_u16(val.as_i32().unwrap_or(0) as u16);
                    }
                    tag::SHORT => {
                        writer.write_u8(tag::SHORT);
                        writer.write_i16(val.as_i32().unwrap_or(0) as i16);
                    }
                    tag::INT => {
                        writer.write_u8(tag::INT);
                        writer.write_i32(val.as_i32().unwrap_or(0));
                    }
                    tag::LONG => {
                        writer.write_u8(tag::LONG);
                        writer.write_i64(val.as_i64().unwrap_or(0));
                    }
                    tag::FLOAT => {
                        writer.write_u8(tag::FLOAT);
                        writer.write_f32(val.as_f32().unwrap_or(0.0));
                    }
                    tag::DOUBLE => {
                        writer.write_u8(tag::DOUBLE);
                        writer.write_f64(val.as_f64().unwrap_or(0.0));
                    }
                    _ => {
                        writer.write_tagged_object_id(
                            IdRegistry::tag_for_object(&val),
                            session.ids.object_id(&val),
                        );
                    }
                }
            }
            Ok(writer)
        }
        // 2: SetValues (tagged)
        2 => {
            let count = reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            let count = usize::try_from(count).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            for _ in 0..count {
                let slot = reader
                    .read_i32()
                    .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
                let slot_idx = usize::try_from(slot).map_err(|_| error_code::INVALID_SLOT)?;
                let (_val_tag, val) = read_tagged_value(reader, &session.ids)?;
                session
                    .env
                    .set_local_value(tid, fref.depth, slot_idx, val)
                    .await
                    .map_err(map_jvmti_error)?;
            }
            Ok(writer)
        }
        // 3: ThisObject
        3 => {
            let this_val = session
                .env
                .get_local_instance(tid, fref.depth)
                .await
                .map_err(map_jvmti_error)?;
            writer.write_tagged_object_id(
                IdRegistry::tag_for_object(&this_val),
                session.ids.object_id(&this_val),
            );
            Ok(writer)
        }
        // 4: PopFrames
        4 => {
            session
                .env
                .pop_frames(tid, fref.depth + 1)
                .await
                .map_err(map_jvmti_error)?;
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}

// ---------------------------------------------------------------------------
// Set 17: ClassObjectReference
// ---------------------------------------------------------------------------

async fn handle_class_object_reference(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    if command != 1 {
        return Err(error_code::NOT_IMPLEMENTED);
    }
    let class_obj_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let val = session
        .ids
        .get_object(class_obj_id)
        .ok_or(error_code::INVALID_OBJECT)?;
    let class = if let Ok(registry) = ristretto_types::ClassRegistry::for_vm(&*session.vm)
        && let Some(cls) = registry.class(&val)
    {
        cls
    } else {
        // Fallback: match by Class.name field against loaded classes.
        let name = val
            .as_object_ref()
            .ok()
            .and_then(|o| o.value("name").ok())
            .and_then(|v| v.as_string().ok())
            .ok_or(error_code::INVALID_OBJECT)?;
        let internal = name.replace('.', "/");
        let loaded = collect_loaded_classes(&session.vm).await;
        loaded
            .into_iter()
            .find(|c| c.name() == internal)
            .ok_or(error_code::INVALID_OBJECT)?
    };
    let mut writer = PacketWriter::new();
    writer.write_u8(IdRegistry::type_tag_for(&class));
    writer.write_id(session.ids.reference_type_id(&class));
    Ok(writer)
}

// ---------------------------------------------------------------------------
// Set 18: ModuleReference
// ---------------------------------------------------------------------------

fn handle_module_reference(
    session: &Arc<JdwpSession>,
    command: u8,
    reader: &mut PacketReader<'_>,
) -> CmdResult {
    let module_id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let module_val = session
        .ids
        .get_object(module_id)
        .ok_or(error_code::INVALID_MODULE)?;
    let obj = module_val
        .as_object_ref()
        .map_err(|_| error_code::INVALID_MODULE)?;
    let mut writer = PacketWriter::new();

    match command {
        // 1: Name
        1 => {
            let name = obj
                .value("name")
                .ok()
                .filter(|v| !v.is_null())
                .and_then(|v| v.as_string().ok())
                .unwrap_or_default();
            writer.write_string(&name);
            Ok(writer)
        }
        // 2: ClassLoader
        2 => {
            let loader_id = obj
                .value("loader")
                .ok()
                .filter(|v| !v.is_null())
                .map_or(0, |l| session.ids.object_id(&l));
            writer.write_id(loader_id);
            Ok(writer)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    }
}

// ---------------------------------------------------------------------------
// Shared Helpers
// ---------------------------------------------------------------------------

async fn invoke_on_suspended_thread(
    session: &Arc<JdwpSession>,
    thread_obj_id: u64,
    class: Arc<Class>,
    method: Arc<ristretto_classloader::Method>,
    arguments: Vec<Value>,
    single_threaded: bool,
) -> Result<(Option<Value>, Option<Value>), u16> {
    let tid = session
        .ids
        .thread_id_for_object_id(thread_obj_id)
        .ok_or(error_code::INVALID_THREAD)?;
    let ts = session.vm.jvmti_manager().thread_state(tid);
    if ts.suspend_count() == 0 {
        return Err(error_code::THREAD_NOT_SUSPENDED);
    }

    let (reply_tx, reply_rx) = oneshot::channel();
    ts.push_action(PendingThreadAction::Invoke(SuspendedInvokeRequest {
        class,
        method,
        arguments,
        single_threaded,
        reply: reply_tx,
    }));

    match reply_rx.await {
        Ok(Ok(val)) => Ok((val, None)),
        Ok(Err(SuspendedInvokeError::Exception(exc))) => Ok((None, Some(exc))),
        Ok(Err(SuspendedInvokeError::Internal(_))) | Err(_) => Err(error_code::INTERNAL),
    }
}

fn write_exception_tagged_id(writer: &mut PacketWriter, exc: Option<&Value>, ids: &IdRegistry) {
    match exc {
        Some(val) if !val.is_null() => {
            writer.write_tagged_object_id(IdRegistry::tag_for_object(val), ids.object_id(val));
        }
        _ => {
            writer.write_tagged_object_id(tag::OBJECT, 0);
        }
    }
}

fn read_tagged_arguments(
    reader: &mut PacketReader<'_>,
    ids: &IdRegistry,
) -> Result<Vec<Value>, u16> {
    let count = reader
        .read_i32()
        .map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let count = usize::try_from(count).map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let mut args = Vec::with_capacity(count);
    for _ in 0..count {
        let (_tag, val) = read_tagged_value(reader, ids)?;
        args.push(val);
    }
    Ok(args)
}

fn read_tagged_value(reader: &mut PacketReader<'_>, ids: &IdRegistry) -> Result<(u8, Value), u16> {
    let value_tag = reader.read_u8().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
    let val = read_untagged_by_tag(reader, value_tag, ids)?;
    Ok((value_tag, val))
}

fn read_untagged_value(
    reader: &mut PacketReader<'_>,
    field_type: &FieldType,
    ids: &IdRegistry,
) -> Result<Value, u16> {
    let value_tag = match field_type {
        FieldType::Base(BaseType::Boolean) => tag::BOOLEAN,
        FieldType::Base(BaseType::Byte) => tag::BYTE,
        FieldType::Base(BaseType::Char) => tag::CHAR,
        FieldType::Base(BaseType::Short) => tag::SHORT,
        FieldType::Base(BaseType::Int) => tag::INT,
        FieldType::Base(BaseType::Long) => tag::LONG,
        FieldType::Base(BaseType::Float) => tag::FLOAT,
        FieldType::Base(BaseType::Double) => tag::DOUBLE,
        FieldType::Object(_) => tag::OBJECT,
        FieldType::Array(_) => tag::ARRAY,
    };
    read_untagged_by_tag(reader, value_tag, ids)
}

fn read_untagged_by_tag(
    reader: &mut PacketReader<'_>,
    value_tag: u8,
    ids: &IdRegistry,
) -> Result<Value, u16> {
    match value_tag {
        tag::BOOLEAN => Ok(Value::Int(i32::from(
            reader
                .read_bool()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?,
        ))),
        tag::BYTE => Ok(Value::Int(i32::from(
            reader.read_i8().map_err(|_| error_code::ILLEGAL_ARGUMENT)?,
        ))),
        tag::CHAR => Ok(Value::Int(i32::from(
            reader
                .read_u16()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?,
        ))),
        tag::SHORT => Ok(Value::Int(i32::from(
            reader
                .read_i16()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?,
        ))),
        tag::INT => Ok(Value::Int(
            reader
                .read_i32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?,
        )),
        tag::LONG => Ok(Value::Long(
            reader
                .read_i64()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?,
        )),
        tag::FLOAT => Ok(Value::Float(
            reader
                .read_f32()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?,
        )),
        tag::DOUBLE => Ok(Value::Double(
            reader
                .read_f64()
                .map_err(|_| error_code::ILLEGAL_ARGUMENT)?,
        )),
        tag::VOID => Ok(Value::Unused),
        tag::OBJECT
        | tag::ARRAY
        | tag::STRING
        | tag::THREAD
        | tag::THREAD_GROUP
        | tag::CLASS_LOADER
        | tag::CLASS_OBJECT => {
            let id = reader.read_id().map_err(|_| error_code::ILLEGAL_ARGUMENT)?;
            ids.get_object(id).ok_or(error_code::INVALID_OBJECT)
        }
        _ => Err(error_code::INVALID_TAG),
    }
}

fn array_component_tag(array_class_name: &str) -> u8 {
    let rest = array_class_name.strip_prefix('[').unwrap_or("");
    match rest.as_bytes().first().copied() {
        Some(b'Z') => tag::BOOLEAN,
        Some(b'B') => tag::BYTE,
        Some(b'C') => tag::CHAR,
        Some(b'S') => tag::SHORT,
        Some(b'I') => tag::INT,
        Some(b'J') => tag::LONG,
        Some(b'F') => tag::FLOAT,
        Some(b'D') => tag::DOUBLE,
        Some(b'[') => tag::ARRAY,
        _ => tag::OBJECT,
    }
}

fn read_thread_group_value(thread_obj: &Value) -> Option<Value> {
    let obj = thread_obj.as_object_ref().ok()?;
    if let Ok(holder) = obj.value("holder")
        && let Ok(holder_obj) = holder.as_object_ref()
        && let Ok(group) = holder_obj.value("group")
        && !group.is_null()
    {
        return Some(group);
    }
    obj.value("group").ok().filter(|v| !v.is_null())
}

fn is_virtual_thread_object(thread_obj: &Value) -> bool {
    thread_obj
        .as_object_ref()
        .is_ok_and(|o| o.class().name() == "java/lang/VirtualThread")
}

async fn collect_top_level_thread_groups(session: &Arc<JdwpSession>) -> Vec<u64> {
    let mut seen = AHashSet::new();
    let mut result = Vec::new();
    if let Ok(threads) = session.env.get_all_threads().await {
        for thread in threads {
            let tobj = thread.java_object().await;
            if tobj.is_null() {
                continue;
            }
            let Some(mut group) = read_thread_group_value(&tobj) else {
                continue;
            };
            while let Ok(obj) = group.as_object_ref()
                && let Ok(parent) = obj.value("parent")
                && !parent.is_null()
            {
                drop(obj);
                group = parent;
            }
            let gid = session.ids.object_id(&group);
            if gid != 0 && seen.insert(gid) {
                result.push(gid);
            }
        }
    }
    result
}
