//! JNI reflection conversion functions (`FromReflectedMethod`, `FromReflectedField`,
//! `ToReflectedMethod`, `ToReflectedField`).

#![expect(
    unsafe_code,
    reason = "C-ABI JNI reflection functions convert between jobject and jmethodID/jfieldID"
)]

use super::{
    env_ref, ffi_guard, resolve_jclass, run_async, set_error_as_exception, throw_java_error,
};
use crate::JavaError;
use crate::jni::types::{JNIEnv, jboolean, jclass, jfieldID, jmethodID, jobject};
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{CONSTRUCTOR_NAME, FieldAccessFlags, JAVA_14, JavaStr};
use ristretto_classloader::{Reference, Value};
use ristretto_intrinsics::java::lang::class::get_class_no_init;
use ristretto_types::{JavaObject, Thread as _};
use std::ptr::null_mut;
use std::sync::Arc;

/// `FromReflectedMethod(JNIEnv *env, jobject method)`.
pub(crate) unsafe extern "system" fn from_reflected_method(
    env: *mut JNIEnv,
    method: jobject,
) -> jmethodID {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        let Some(gc_obj) = env.resolve_object(method) else {
            return null_mut();
        };
        let (clazz_val, slot) = {
            let Ok(obj) = gc_obj.as_object_view() else {
                return null_mut();
            };
            let class_name = obj.class().name();
            if class_name != "java/lang/reflect/Method"
                && class_name != "java/lang/reflect/Constructor"
            {
                return null_mut();
            }
            let Ok(clazz_val) = obj.value("clazz") else {
                return null_mut();
            };
            let Ok(slot) = obj.value("slot").and_then(|v| v.as_i32()) else {
                return null_mut();
            };
            (clazz_val, slot)
        };
        let Ok(slot_idx) = usize::try_from(slot) else {
            return null_mut();
        };
        let thread = Arc::clone(&env.thread);
        let declaring_class =
            match run_async(
                env,
                async move { get_class_no_init(&*thread, &clazz_val).await },
            ) {
                Ok(class) => class,
                Err(error) => {
                    set_error_as_exception(env, error);
                    return null_mut();
                }
            };
        let Some(resolved_method) = declaring_class.methods().get(slot_idx).cloned() else {
            return null_mut();
        };
        env.runtime
            .ids
            .intern_method(declaring_class, resolved_method)
    })
}

/// `FromReflectedField(JNIEnv *env, jobject field)`.
pub(crate) unsafe extern "system" fn from_reflected_field(
    env: *mut JNIEnv,
    field: jobject,
) -> jfieldID {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        let Some(gc_obj) = env.resolve_object(field) else {
            return null_mut();
        };
        let (clazz_val, field_name, slot) = {
            let Ok(obj) = gc_obj.as_object_view() else {
                return null_mut();
            };
            if obj.class().name() != "java/lang/reflect/Field" {
                return null_mut();
            }
            let Ok(clazz_val) = obj.value("clazz") else {
                return null_mut();
            };
            let Ok(field_name) = obj.value("name").and_then(|v| v.as_string()) else {
                return null_mut();
            };
            let slot = obj.value("slot").and_then(|v| v.as_i32()).ok();
            (clazz_val, field_name, slot)
        };
        let thread = Arc::clone(&env.thread);
        let declaring_class =
            match run_async(
                env,
                async move { get_class_no_init(&*thread, &clazz_val).await },
            ) {
                Ok(class) => class,
                Err(error) => {
                    set_error_as_exception(env, error);
                    return null_mut();
                }
            };
        // Prefer exact slot/offset lookup on `declared_fields()`, matching
        // `java/lang/reflect/Field` resolution, with fallback to name lookup.
        let resolved_field = slot
            .and_then(|s| u16::try_from(s).ok())
            .and_then(|slot_u16| {
                declaring_class
                    .declared_fields()
                    .into_iter()
                    .find(|f| f.offset() == slot_u16 && f.name() == field_name)
            })
            .or_else(|| declaring_class.declared_field(&field_name).ok());
        let Some(resolved_field) = resolved_field else {
            return null_mut();
        };
        env.runtime
            .ids
            .intern_field(declaring_class, resolved_field)
    })
}

/// Encodes `RuntimeVisibleAnnotations` bytes for reflection objects.
async fn encode_annotations(
    collector: &Arc<ristretto_gc::GarbageCollector>,
    runtime_annotations: &[ristretto_classfile::attributes::Annotation],
) -> crate::Result<Value> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&u16::try_from(runtime_annotations.len())?.to_be_bytes());
    for annotation in runtime_annotations {
        annotation.to_bytes(&mut bytes)?;
    }
    let signed: &[i8] = zerocopy::transmute_ref!(bytes.as_slice());
    Ok(Value::try_new_object_async(collector, Reference::from(signed.to_vec())).await?)
}

/// Constructs a `java.lang.reflect.Constructor` or `java.lang.reflect.Method` object for `method`.
#[expect(
    clippy::too_many_lines,
    reason = "populates parameter types, checked exceptions, signature, and annotations matching Class.getDeclaredMethods0"
)]
async fn build_reflected_executable(
    thread: &Arc<crate::Thread>,
    declaring_class: &Arc<ristretto_classloader::Class>,
    method: &Arc<ristretto_classloader::Method>,
    slot: usize,
) -> crate::Result<Value> {
    let vm = thread.vm()?;
    let collector = vm.garbage_collector();
    let class_object = declaring_class.to_object(&**thread).await?;
    let class_array = thread.class("[Ljava/lang/Class;").await?;

    let mut param_classes = Vec::with_capacity(method.parameters().len());
    for parameter in method.parameters() {
        let class_name = parameter.class_name();
        let param_class = thread
            .load_referenced_class(declaring_class, &JavaStr::cow_from_str(&class_name))
            .await?;
        param_classes.push(param_class.to_object(&**thread).await?);
    }
    let parameter_types = Value::try_new_object_async(
        collector,
        Reference::try_from((class_array.clone(), param_classes))?,
    )
    .await?;

    let mut exc_classes = Vec::new();
    let mut method_signature = Value::Object(None);
    let mut annotations = Value::Object(None);
    let mut parameter_annotations = Value::Object(None);
    let mut annotation_default = Value::Object(None);
    let constant_pool = &declaring_class.class_file().constant_pool;

    for attribute in method.attributes() {
        match attribute {
            Attribute::Exceptions {
                exception_indexes, ..
            } => {
                for idx in exception_indexes {
                    let exc_name = constant_pool.try_get_class(*idx)?;
                    let exc_class = thread
                        .load_referenced_class(declaring_class, exc_name)
                        .await?;
                    exc_classes.push(exc_class.to_object(&**thread).await?);
                }
            }
            Attribute::Signature {
                signature_index, ..
            } => {
                let signature = constant_pool.try_get_utf8(*signature_index)?;
                method_signature = signature.to_object(&**thread).await?;
            }
            Attribute::RuntimeVisibleAnnotations {
                annotations: runtime_annotations,
                ..
            } => {
                annotations = encode_annotations(collector, runtime_annotations).await?;
            }
            Attribute::RuntimeVisibleParameterAnnotations {
                parameter_annotations: runtime_param_annotations,
                ..
            } => {
                let mut bytes = Vec::new();
                bytes.push(u8::try_from(runtime_param_annotations.len())?);
                for pa in runtime_param_annotations {
                    pa.to_bytes(&mut bytes)?;
                }
                let signed: &[i8] = zerocopy::transmute_ref!(bytes.as_slice());
                parameter_annotations =
                    Value::try_new_object_async(collector, Reference::from(signed.to_vec()))
                        .await?;
            }
            Attribute::AnnotationDefault { element, .. } => {
                let mut bytes = Vec::new();
                element.to_bytes(&mut bytes)?;
                let signed: &[i8] = zerocopy::transmute_ref!(bytes.as_slice());
                annotation_default =
                    Value::try_new_object_async(collector, Reference::from(signed.to_vec()))
                        .await?;
            }
            _ => {}
        }
    }

    let checked_exceptions =
        Value::try_new_object_async(collector, Reference::try_from((class_array, exc_classes))?)
            .await?;
    let modifiers = Value::Int(i32::from(method.access_flags().bits()));
    let slot_val = Value::Int(i32::try_from(slot).unwrap_or(0));

    if method.name() == CONSTRUCTOR_NAME {
        thread
            .object(
                "java/lang/reflect/Constructor",
                "Ljava/lang/Class;[Ljava/lang/Class;[Ljava/lang/Class;IILjava/lang/String;[B[B",
                &[
                    class_object,
                    parameter_types,
                    checked_exceptions,
                    modifiers,
                    slot_val,
                    method_signature,
                    annotations,
                    parameter_annotations,
                ],
            )
            .await
    } else {
        let method_name = thread.intern_string(method.name()).await?;
        let return_type = if let Some(ret) = method.return_type() {
            let class_name = ret.class_name();
            let ret_class = thread
                .load_referenced_class(declaring_class, &JavaStr::cow_from_str(&class_name))
                .await?;
            ret_class.to_object(&**thread).await?
        } else {
            let void_class = thread.class("void").await?;
            void_class.to_object(&**thread).await?
        };
        thread
            .object(
                "java/lang/reflect/Method",
                "Ljava/lang/Class;Ljava/lang/String;[Ljava/lang/Class;Ljava/lang/Class;[Ljava/lang/Class;IILjava/lang/String;[B[B[B",
                &[
                    class_object,
                    method_name,
                    parameter_types,
                    return_type,
                    checked_exceptions,
                    modifiers,
                    slot_val,
                    method_signature,
                    annotations,
                    parameter_annotations,
                    annotation_default,
                ],
            )
            .await
    }
}

/// `ToReflectedMethod(JNIEnv *env, jclass cls, jmethodID methodID, jboolean isStatic)`.
pub(crate) unsafe extern "system" fn to_reflected_method(
    env: *mut JNIEnv,
    cls: jclass,
    method_id: jmethodID,
    _is_static: jboolean,
) -> jobject {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        if resolve_jclass(env, cls, false).is_none() {
            return null_mut();
        }
        // SAFETY: `method_id` was issued by this VM's `IdRegistry`.
        let Some(entry) = (unsafe { env.runtime.ids.resolve_method(method_id) }) else {
            throw_java_error(
                env,
                JavaError::NullPointerException(Some("jmethodID is null".to_string())),
            );
            return null_mut();
        };
        let declaring_class = Arc::clone(&entry.declaring_class);
        let method = Arc::clone(&entry.method);
        let methods = declaring_class.methods();
        let Some(slot) = methods
            .iter()
            .position(|m| Arc::ptr_eq(m, &method))
            .or_else(|| {
                // Fall back to `(name, descriptor)` after JVMTI `RedefineClasses`/`RetransformClasses`.
                methods.iter().position(|m| {
                    m.name() == method.name() && m.descriptor() == method.descriptor()
                })
            })
        else {
            throw_java_error(
                env,
                JavaError::NoSuchMethodError(format!(
                    "{}.{}{}",
                    declaring_class.name(),
                    method.name(),
                    method.descriptor()
                )),
            );
            return null_mut();
        };
        let thread = Arc::clone(&env.thread);

        let result = run_async(env, async move {
            build_reflected_executable(&thread, &declaring_class, &method, slot).await
        });

        match result {
            Ok(obj) => env.new_local_ref(&obj),
            Err(error) => {
                set_error_as_exception(env, error);
                null_mut()
            }
        }
    })
}

/// `ToReflectedField(JNIEnv *env, jclass cls, jfieldID fieldID, jboolean isStatic)`.
pub(crate) unsafe extern "system" fn to_reflected_field(
    env: *mut JNIEnv,
    cls: jclass,
    field_id: jfieldID,
    _is_static: jboolean,
) -> jobject {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        if resolve_jclass(env, cls, false).is_none() {
            return null_mut();
        }
        // SAFETY: `field_id` was issued by this VM's `IdRegistry`.
        let Some(entry) = (unsafe { env.runtime.ids.resolve_field(field_id) }) else {
            throw_java_error(
                env,
                JavaError::NullPointerException(Some("jfieldID is null".to_string())),
            );
            return null_mut();
        };
        let declaring_class = Arc::clone(&entry.declaring_class);
        let field = Arc::clone(&entry.field);
        let slot = i32::from(field.offset());
        let thread = Arc::clone(&env.thread);

        let result = run_async(env, async move {
            let vm = thread.vm()?;
            let collector = vm.garbage_collector();
            let class_object = declaring_class.to_object(&*thread).await?;
            let field_name = thread.intern_string(field.name()).await?;
            let field_type_class_name = field.field_type().class_name();
            let field_type = thread
                .load_referenced_class(
                    &declaring_class,
                    &JavaStr::cow_from_str(&field_type_class_name),
                )
                .await?
                .to_object(&*thread)
                .await?;
            let access_flags = field.access_flags();
            let modifiers = Value::Int(i32::from(access_flags.bits()));
            let slot_val = Value::Int(slot);

            let mut field_signature = Value::Object(None);
            let mut annotations = Value::Object(None);
            let constant_pool = &declaring_class.class_file().constant_pool;
            for attribute in field.attributes() {
                match attribute {
                    Attribute::Signature {
                        signature_index, ..
                    } => {
                        let sig = constant_pool.try_get_utf8(*signature_index)?;
                        field_signature = sig.to_object(&*thread).await?;
                    }
                    Attribute::RuntimeVisibleAnnotations {
                        annotations: runtime_annotations,
                        ..
                    } => {
                        annotations = encode_annotations(collector, runtime_annotations).await?;
                    }
                    _ => {}
                }
            }

            if vm.java_major_version() <= JAVA_14.java() {
                thread
                    .object(
                        "java/lang/reflect/Field",
                        "Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;IILjava/lang/String;[B",
                        &[
                            class_object,
                            field_name,
                            field_type,
                            modifiers,
                            slot_val,
                            field_signature,
                            annotations,
                        ],
                    )
                    .await
            } else {
                let trusted_final =
                    access_flags.contains(FieldAccessFlags::FINAL | FieldAccessFlags::STATIC);
                thread
                    .object(
                        "java/lang/reflect/Field",
                        "Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;IZILjava/lang/String;[B",
                        &[
                            class_object,
                            field_name,
                            field_type,
                            modifiers,
                            Value::from(trusted_final),
                            slot_val,
                            field_signature,
                            annotations,
                        ],
                    )
                    .await
            }
        });

        match result {
            Ok(obj) => env.new_local_ref(&obj),
            Err(error) => {
                set_error_as_exception(env, error);
                null_mut()
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigurationBuilder, VM};
    use ristretto_classloader::Object;

    #[test]
    fn reflection_functions_handle_null_env_safely() {
        // SAFETY: Null `JNIEnv*` is safely rejected by `env_ref`.
        unsafe {
            assert!(from_reflected_method(null_mut(), null_mut()).is_null());
            assert!(from_reflected_field(null_mut(), null_mut()).is_null());
            assert!(to_reflected_method(null_mut(), null_mut(), null_mut(), 0).is_null());
            assert!(to_reflected_field(null_mut(), null_mut(), null_mut(), 0).is_null());
        }
    }

    #[tokio::test]
    async fn reflection_conversions_and_error_paths() -> crate::Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;

        let deprecated_cls = thread.class("java/lang/Deprecated").await?;
        let collections_cls = thread.class("java/util/Collections").await?;
        let obj_cls = thread.class("java/lang/Object").await?;
        let str_cls = thread.class("java/lang/String").await?;

        let deprecated_obj = deprecated_cls.to_object(&*thread).await?;
        let collections_obj = collections_cls.to_object(&*thread).await?;
        let obj_cls_obj = obj_cls.to_object(&*thread).await?;

        // `Deprecated.since()` has AnnotationDefault attribute; `Collections.EMPTY_LIST` has Signature attribute.
        let since_method = deprecated_cls
            .method("since", "()Ljava/lang/String;")
            .ok_or_else(|| crate::Error::InternalError("missing Deprecated.since".to_string()))?;
        let since_mid = runtime
            .ids
            .intern_method(Arc::clone(&deprecated_cls), Arc::clone(&since_method));
        // Forged jmethodID pointing to `since_method` declared on `obj_cls` (not in `obj_cls.methods()`).
        let missing_mid = runtime
            .ids
            .intern_method(Arc::clone(&obj_cls), since_method);

        let empty_list_field = collections_cls.declared_field("EMPTY_LIST")?;
        let empty_list_fid = runtime
            .ids
            .intern_field(Arc::clone(&collections_cls), empty_list_field);

        // Construct malformed `java/lang/reflect/Method` (negative slot, OOB slot, null clazz)
        // and `java/lang/reflect/Field` (invalid slot falling back to name, missing field).
        let method_cls = thread.class("java/lang/reflect/Method").await?;
        let bad_neg_method = Value::from_object(
            vm.garbage_collector(),
            Object::new_in(vm.garbage_collector(), Arc::clone(&method_cls))?,
        );
        bad_neg_method
            .as_object_mut()?
            .set_value("slot", Value::Int(-1))?;

        let bad_oob_method = Value::from_object(
            vm.garbage_collector(),
            Object::new_in(vm.garbage_collector(), Arc::clone(&method_cls))?,
        );
        bad_oob_method
            .as_object_mut()?
            .set_value("clazz", obj_cls_obj.clone())?;
        bad_oob_method
            .as_object_mut()?
            .set_value("slot", Value::Int(9999))?;

        let bad_null_clazz_method = Value::from_object(
            vm.garbage_collector(),
            Object::new_in(vm.garbage_collector(), method_cls)?,
        );
        bad_null_clazz_method
            .as_object_mut()?
            .set_value("slot", Value::Int(0))?;

        let field_cls = thread.class("java/lang/reflect/Field").await?;
        let missing_field_obj = Value::from_object(
            vm.garbage_collector(),
            Object::new_in(vm.garbage_collector(), field_cls)?,
        );
        let missing_name = "doesNotExistField".to_object(&*thread).await?;
        {
            let mut view = missing_field_obj.as_object_mut()?;
            view.set_value("clazz", str_cls.to_object(&*thread).await?)?;
            view.set_value("name", missing_name)?;
            view.set_value("slot", Value::Int(9999))?;
        }

        let guard = runtime.enter_native_call(thread);
        let env_box = guard.env_box();
        let env = guard.env_ptr();
        let dep_ref = env_box.new_local_ref(&deprecated_obj);
        let col_ref = env_box.new_local_ref(&collections_obj);
        let obj_cls_ref = env_box.new_local_ref(&obj_cls_obj);

        // `ToReflectedMethod` with AnnotationDefault + `ToReflectedField` with Signature.
        // SAFETY: `env` and references/IDs are valid within this guard.
        let refl_since = unsafe { to_reflected_method(env, dep_ref, since_mid, 0) };
        assert!(!refl_since.is_null());
        // SAFETY: `env` and references/IDs are valid within this guard.
        let refl_field = unsafe { to_reflected_field(env, col_ref, empty_list_fid, 1) };
        assert!(!refl_field.is_null());

        // `ToReflectedMethod` with missing method throws NoSuchMethodError.
        // SAFETY: `env` and `missing_mid` are valid within this guard.
        assert!(unsafe { to_reflected_method(env, obj_cls_ref, missing_mid, 0) }.is_null());
        assert!(env_box.take_pending_exception().is_some());

        // `FromReflectedMethod` / `FromReflectedField` edge cases.
        let neg_ref = env_box.new_local_ref(&bad_neg_method);
        let oob_ref = env_box.new_local_ref(&bad_oob_method);
        let null_cls_ref = env_box.new_local_ref(&bad_null_clazz_method);
        let missing_f_ref = env_box.new_local_ref(&missing_field_obj);
        // SAFETY: `env` and local refs are valid within this guard.
        unsafe {
            assert!(from_reflected_method(env, neg_ref).is_null());
            assert!(from_reflected_method(env, oob_ref).is_null());
            assert!(from_reflected_method(env, null_cls_ref).is_null());
            let _ = env_box.take_pending_exception();
            assert!(from_reflected_field(env, missing_f_ref).is_null());
        }

        drop(guard);
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "covers reflected method/field signature, annotation, primitive, and null-guard paths"
    )]
    #[tokio::test]
    async fn reflection_encodes_signature_and_annotation_attributes() -> crate::Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;

        let mut class_file = ristretto_classfile::ClassFile::default();
        let this_idx = class_file.constant_pool.add_class("SyntheticReflectTest")?;
        let super_idx = class_file.constant_pool.add_class("java/lang/Object")?;
        let sig_attr = class_file.constant_pool.add_utf8("Signature")?;
        let visible_ann_attr = class_file
            .constant_pool
            .add_utf8("RuntimeVisibleAnnotations")?;
        let param_ann_attr = class_file
            .constant_pool
            .add_utf8("RuntimeVisibleParameterAnnotations")?;
        let ann_type_idx = class_file
            .constant_pool
            .add_utf8("Ljava/lang/Deprecated;")?;
        let method_name_idx = class_file.constant_pool.add_utf8("annotatedMethod")?;
        let method_desc_idx = class_file
            .constant_pool
            .add_utf8("(Ljava/lang/String;)Ljava/lang/String;")?;
        let method_sig_idx = class_file
            .constant_pool
            .add_utf8("(Ljava/lang/String;)Ljava/lang/String;")?;
        let field_name_idx = class_file.constant_pool.add_utf8("annotatedField")?;
        let field_desc_idx = class_file.constant_pool.add_utf8("Ljava/lang/String;")?;
        let field_sig_idx = class_file.constant_pool.add_utf8("Ljava/lang/String;")?;
        class_file.this_class = this_idx;
        class_file.super_class = super_idx;
        let ann = ristretto_classfile::attributes::Annotation {
            type_index: ann_type_idx,
            elements: Vec::new(),
        };
        class_file.methods.push(ristretto_classfile::Method {
            access_flags: ristretto_classfile::MethodAccessFlags::PUBLIC,
            name_index: method_name_idx,
            descriptor_index: method_desc_idx,
            attributes: vec![
                Attribute::Signature {
                    name_index: sig_attr,
                    signature_index: method_sig_idx,
                },
                Attribute::RuntimeVisibleAnnotations {
                    name_index: visible_ann_attr,
                    annotations: vec![ann.clone()],
                },
                Attribute::RuntimeVisibleParameterAnnotations {
                    name_index: param_ann_attr,
                    parameter_annotations: vec![
                        ristretto_classfile::attributes::ParameterAnnotation {
                            annotations: vec![ann.clone()],
                        },
                    ],
                },
            ],
        });
        class_file.fields.push(ristretto_classfile::Field {
            access_flags: FieldAccessFlags::PUBLIC,
            name_index: field_name_idx,
            descriptor_index: field_desc_idx,
            field_type: ristretto_classfile::FieldType::Object(
                ristretto_classfile::JavaString::from("java/lang/String"),
            ),
            attributes: vec![
                Attribute::Signature {
                    name_index: sig_attr,
                    signature_index: field_sig_idx,
                },
                Attribute::RuntimeVisibleAnnotations {
                    name_index: visible_ann_attr,
                    annotations: vec![ann],
                },
            ],
        });
        let synth_cls = ristretto_classloader::Class::from(None, class_file)?;
        let synth_cls_obj = synth_cls.to_object(&*thread).await?;
        let synth_method = synth_cls
            .method("annotatedMethod", "(Ljava/lang/String;)Ljava/lang/String;")
            .ok_or_else(|| crate::Error::InternalError("missing annotatedMethod".to_string()))?;
        let method_id = runtime
            .ids
            .intern_method(Arc::clone(&synth_cls), synth_method);
        let synth_field = synth_cls.declared_field("annotatedField")?;
        let field_id = runtime
            .ids
            .intern_field(Arc::clone(&synth_cls), synth_field);

        let guard = runtime.enter_native_call(thread);
        let env_box = guard.env_box();
        let env = guard.env_ptr();
        let synth_ref = env_box.new_local_ref(&synth_cls_obj);

        // SAFETY: `env`, `synth_ref`, and interned IDs are valid within this guard.
        unsafe {
            assert!(!to_reflected_method(env, synth_ref, method_id, 0).is_null());
            assert!(!to_reflected_field(env, synth_ref, field_id, 0).is_null());

            // Null env, null IDs, and wrong object types for all 4 reflection entry points.
            assert!(from_reflected_method(null_mut(), null_mut()).is_null());
            assert!(from_reflected_field(null_mut(), null_mut()).is_null());
            assert!(to_reflected_method(null_mut(), null_mut(), null_mut(), 0).is_null());
            assert!(to_reflected_field(null_mut(), null_mut(), null_mut(), 0).is_null());

            assert!(from_reflected_method(env, null_mut()).is_null());
            assert!(from_reflected_field(env, null_mut()).is_null());
            assert!(to_reflected_method(env, synth_ref, null_mut(), 0).is_null());
            let _ = env_box.take_pending_exception();
            assert!(to_reflected_field(env, synth_ref, null_mut(), 0).is_null());
            let _ = env_box.take_pending_exception();
            assert!(from_reflected_method(env, synth_ref).is_null());
            let _ = env_box.take_pending_exception();
            assert!(from_reflected_field(env, synth_ref).is_null());
            let _ = env_box.take_pending_exception();
        }

        // Cover `to_reflected_field` across all 8 primitive field types + array field!
        let mut prim_cf = ristretto_classfile::ClassFile {
            version: ristretto_classfile::JAVA_21,
            access_flags: ristretto_classfile::ClassAccessFlags::PUBLIC
                | ristretto_classfile::ClassAccessFlags::SUPER,
            ..Default::default()
        };
        let prim_this = prim_cf.constant_pool.add_class("JniReflPrimFields")?;
        let prim_super = prim_cf.constant_pool.add_class("java/lang/Object")?;
        prim_cf.this_class = prim_this;
        prim_cf.super_class = prim_super;
        let prim_defs = [
            (
                "fz",
                "Z",
                ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Boolean),
            ),
            (
                "fb",
                "B",
                ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Byte),
            ),
            (
                "fc",
                "C",
                ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Char),
            ),
            (
                "fs",
                "S",
                ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Short),
            ),
            (
                "fi",
                "I",
                ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Int),
            ),
            (
                "fj",
                "J",
                ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Long),
            ),
            (
                "ff",
                "F",
                ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Float),
            ),
            (
                "fd",
                "D",
                ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Double),
            ),
            (
                "fa",
                "[I",
                ristretto_classfile::FieldType::Array(Box::new(
                    ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Int),
                )),
            ),
        ];
        for (fname, fdesc, ftype) in &prim_defs {
            let ni = prim_cf.constant_pool.add_utf8(fname)?;
            let di = prim_cf.constant_pool.add_utf8(fdesc)?;
            prim_cf.fields.push(ristretto_classfile::Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: ni,
                descriptor_index: di,
                field_type: ftype.clone(),
                attributes: Vec::new(),
            });
        }
        let prim_cls = ristretto_classloader::Class::from(None, prim_cf)?;
        let prim_cls_obj = prim_cls.to_object(&*env_box.thread).await?;
        let prim_cls_ref = env_box.new_local_ref(&prim_cls_obj);
        for (fname, _, _) in &prim_defs {
            let f = prim_cls.declared_field(*fname)?;
            let fid = runtime.ids.intern_field(Arc::clone(&prim_cls), f);
            // SAFETY: `env`, `prim_cls_ref`, and `fid` are valid within this guard.
            let refl = unsafe { to_reflected_field(env, prim_cls_ref, fid, 0) };
            assert!(!refl.is_null(), "to_reflected_field failed for {fname}");
            // SAFETY: `refl` is a valid `java.lang.reflect.Field` local reference.
            let back = unsafe { from_reflected_field(env, refl) };
            assert!(!back.is_null());
        }

        drop(guard);
        Ok(())
    }
}
