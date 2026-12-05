//! JDWP `VirtualMachine` (command set 1) handler.

use super::helpers::{is_virtual_thread_object, map_jvmti_error, read_thread_group_value};
use super::{CmdResult, JdwpSession};
use crate::jdwp::ids::IdRegistry;
use crate::jdwp::protocol::{ID_SIZE, PacketReader, PacketWriter, error_code};
use crate::jvmti::{JvmtiEnv, class_signature, collect_loaded_classes};
use ahash::AHashSet;
use ristretto_classfile::{JAVA_8, JAVA_9};
use ristretto_classloader::Class;
use std::sync::Arc;

#[expect(clippy::too_many_lines)]
pub(super) async fn handle_virtual_machine(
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
