//! JDWP type, method, class loader, and module command set handlers (sets 2–6, 14, 17, 18).

use super::helpers::{
    invoke_on_suspended_thread, map_jvmti_error, read_tagged_arguments, read_untagged_value,
    write_exception_tagged_id,
};
use super::{CmdResult, JdwpSession};
use crate::JavaObject;
use crate::jdwp::events::{write_tagged_return_value, write_tagged_value};
use crate::jdwp::ids::IdRegistry;
use crate::jdwp::protocol::{PacketReader, PacketWriter, error_code, invoke_options, tag};
use crate::jvmti::{
    JvmtiEnv, JvmtiError, class_signature, collect_loaded_classes, extract_generic_signature,
};
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{BaseType, FieldType, JAVA_9};
use ristretto_classloader::{GcObject, Object, Value};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Set 2: ReferenceType
// ---------------------------------------------------------------------------

#[expect(clippy::too_many_lines)]
pub(super) async fn handle_reference_type(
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
            let loader_id = if let Some(loader) =
                class.class_loader().map_err(|_| error_code::INTERNAL)?
                && loader.loader_type() != Some(ristretto_classloader::ClassLoaderType::Bootstrap)
            {
                let helper = session.vm.new_debug_helper_thread();
                let object = loader
                    .to_object(&helper)
                    .await
                    .map_err(|_| error_code::INTERNAL)?;
                session.ids.object_id(&object)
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
pub(super) async fn handle_class_type(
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

pub(super) fn handle_array_type(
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

pub(super) async fn handle_interface_type(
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

pub(super) fn handle_method(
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
            let lines = match JvmtiEnv::get_line_number_table(&method) {
                Ok(lines) => lines,
                Err(JvmtiError::AbsentInformation) => Vec::new(),
                Err(error) => return Err(map_jvmti_error(error)),
            };
            let code_length = method
                .instruction_offset(method.code().len())
                .and_then(|length| i64::try_from(length).ok())
                .ok_or(error_code::INTERNAL)?;
            writer.write_i64(if code_length == 0 { -1 } else { 0 });
            writer.write_i64(code_length - 1);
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
            let entries = if method.is_abstract() {
                Vec::new()
            } else {
                JvmtiEnv::get_local_variable_table(&class, &method).map_err(map_jvmti_error)?
            };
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
            let bytes = if method.is_native() || method.is_abstract() {
                Vec::new()
            } else {
                JvmtiEnv::get_bytecodes(&method).map_err(map_jvmti_error)?
            };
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
// Set 14: ClassLoaderReference
// ---------------------------------------------------------------------------

pub(super) async fn handle_class_loader_reference(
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
// Set 17: ClassObjectReference
// ---------------------------------------------------------------------------

pub(super) async fn handle_class_object_reference(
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

pub(super) fn handle_module_reference(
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
