use super::{jfr_state, read_byte_array};
use crate::java::lang::class::{get_class, get_class_no_init};
use crate::jdk::jfr::internal::state::JfrState;
use ristretto_classfile::VersionSpecification::{
    Any, Equal, GreaterThan, GreaterThanOrEqual, LessThanOrEqual,
};
use ristretto_classfile::{ClassFile, JAVA_8, JAVA_11, JAVA_17, JAVA_21};
use ristretto_classloader::{Class, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{ClassRegistry, JavaObject, Parameters, Result, Thread, VM};
use std::collections::HashSet;
use std::sync::Arc;
use tracing::warn;

#[intrinsic_method(
    "jdk/jfr/internal/JVM.addStringConstant(ZJLjava/lang/String;)Z",
    Equal(JAVA_8)
)]
pub fn add_string_constant_java_8<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let string_ref = parameters.pop_reference()?;
    let id = parameters.pop_long()?;
    let _epoch = parameters.pop_bool()?;
    let Some(string_ref) = string_ref else {
        return Ok(Some(Value::from(false)));
    };
    let text = Value::Object(Some(string_ref)).as_string()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.pools.strings.insert(id, text);
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.addStringConstant(JLjava/lang/String;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn add_string_constant<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let string_ref = parameters.pop_reference()?;
    let id = parameters.pop_long()?;
    let Some(string_ref) = string_ref else {
        return Ok(Some(Value::from(false)));
    };
    let text = Value::Object(Some(string_ref)).as_string()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.pools.strings.insert(id, text);
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.emitEvent(JJJ)Z", Any)]
pub fn emit_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _when = parameters.pop_long()?;
    let _timestamp = parameters.pop_long()?;
    let _event_type_id = parameters.pop_long()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.emitOldObjectSamples(JZ)V",
    LessThanOrEqual(JAVA_11)
)]
pub fn emit_old_object_samples_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _emit_all = parameters.pop_bool()?;
    let _cutoff = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.emitOldObjectSamples(JZZ)V",
    GreaterThan(JAVA_11)
)]
pub fn emit_old_object_samples_1<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _skip_bfs = parameters.pop_bool()?;
    let _emit_all = parameters.pop_bool()?;
    let _cutoff = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("jdk/jfr/internal/JVM.getAllEventClasses()Ljava/util/List;", Any)]
pub async fn get_all_event_classes<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let state = JfrState::for_vm(&*vm)?;

    // Gather all loaded concrete JFR event classes from both ClassRegistry mirrors and JfrState.
    let mut seen_ptrs: HashSet<usize> = HashSet::new();
    let mut event_classes: Vec<Arc<Class>> = Vec::new();
    for cls in ClassRegistry::for_vm(&*vm)?.all_mirrors() {
        if cls.is_jfr_event_class() && seen_ptrs.insert(Arc::as_ptr(&cls) as usize) {
            event_classes.push(cls);
        }
    }
    {
        let mut inner = state.lock()?;
        inner.prune_unloaded_event_classes();
        for cls in &event_classes {
            inner.track_event_class(cls);
        }
        for weak in inner.tracked_event_classes.values() {
            if let Some(cls) = weak.upgrade()
                && seen_ptrs.insert(Arc::as_ptr(&cls) as usize)
            {
                event_classes.push(cls);
            }
        }
    }

    let list = thread
        .object("java/util/ArrayList", "", &[] as &[Value])
        .await?;
    for cls in event_classes {
        // HotSpot's `JVM.getAllEventClasses()` only exposes initialized, non-excluded concrete
        // event classes so querying `FlightRecorder.getEventTypes()` or starting a recording
        // never triggers `<clinit>` on passively loaded classes or throws `NoClassDefFoundError`
        // for classes whose `<clinit>` previously failed.
        if cls.is_jfr_excluded() || !matches!(cls.is_initialized(), Ok(true)) {
            continue;
        }
        let mirror = cls.to_object(&thread).await?;
        let _ = thread
            .try_invoke(
                "java/util/ArrayList",
                "add(Ljava/lang/Object;)Z",
                &[list.clone(), mirror],
            )
            .await?;
    }
    Ok(Some(list))
}

#[intrinsic_method("jdk/jfr/internal/JVM.getAllowedToDoEventRetransforms()Z", Any)]
pub fn get_allowed_to_do_event_retransforms<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}

async fn resolve_class_id<T: Thread + 'static>(
    thread: &Arc<T>,
    clazz_ref: Option<ristretto_classloader::GcObject>,
) -> Result<i64> {
    let Some(clazz_ref) = clazz_ref else {
        return Ok(0);
    };
    let class = get_class_no_init(&**thread, &Value::Object(Some(clazz_ref))).await?;
    let state = jfr_state(thread)?;
    let mut inner = state.lock()?;
    if class.is_jfr_event_class() {
        inner.track_event_class(&class);
    }
    Ok(inner.get_or_assign_class_id(&class))
}

#[intrinsic_method("jdk/jfr/internal/JVM.getClassId(Ljava/lang/Class;)J", Any)]
pub async fn get_class_id<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let clazz = parameters.pop_reference()?;
    let id = resolve_class_id(&thread, clazz).await?;
    Ok(Some(Value::Long(id)))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.getClassIdNonIntrinsic(Ljava/lang/Class;)J",
    LessThanOrEqual(JAVA_11)
)]
pub async fn get_class_id_non_intrinsic<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let clazz = parameters.pop_reference()?;
    let id = resolve_class_id(&thread, clazz).await?;
    Ok(Some(Value::Long(id)))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.getConfiguration(Ljava/lang/Class;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn get_configuration<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(clazz_ref) = parameters.pop_reference()? else {
        return Ok(Some(Value::Object(None)));
    };
    let class = get_class(&*thread, &Value::Object(Some(clazz_ref))).await?;
    let val = class
        .declared_static_value("eventConfiguration")
        .unwrap_or_else(|_| Value::null());
    Ok(Some(val))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.getHandler(Ljava/lang/Class;)Ljava/lang/Object;",
    Equal(JAVA_17)
)]
pub async fn get_handler<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(clazz_ref) = parameters.pop_reference()? else {
        return Ok(Some(Value::Object(None)));
    };
    let class = get_class(&*thread, &Value::Object(Some(clazz_ref))).await?;
    let val = class
        .declared_static_value("eventHandler")
        .unwrap_or_else(|_| Value::null());
    Ok(Some(val))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.getTypeId(Ljava/lang/String;)J",
    GreaterThan(JAVA_11)
)]
pub fn get_type_id_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(name_ref) = parameters.pop_reference()? else {
        return Ok(Some(Value::Long(0)));
    };
    let name = Value::Object(Some(name_ref)).as_string()?;
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    let id = inner.get_or_assign_named_type_id(&name);
    Ok(Some(Value::Long(id)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.getTypeId(Ljava/lang/Class;)J", Any)]
pub async fn get_type_id_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let clazz = parameters.pop_reference()?;
    let id = resolve_class_id(&thread, clazz).await?;
    Ok(Some(Value::Long(id)))
}

#[intrinsic_method("jdk/jfr/internal/JVM.getUnloadedEventClassCount()J", Any)]
pub fn get_unloaded_event_class_count<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let state = jfr_state(&thread)?;
    let mut inner = state.lock()?;
    inner.prune_unloaded_event_classes();
    Ok(Some(Value::Long(inner.unloaded_event_class_count)))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.isExcluded(Ljava/lang/Class;)Z",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn is_excluded_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(clazz_ref) = parameters.pop_reference()? else {
        return Ok(Some(Value::from(false)));
    };
    let class = get_class_no_init(&*thread, &Value::Object(Some(clazz_ref))).await?;
    Ok(Some(Value::from(class.is_jfr_excluded())))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.isInstrumented(Ljava/lang/Class;)Z",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn is_instrumented<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(clazz_ref) = parameters.pop_reference()? else {
        return Ok(Some(Value::from(false)));
    };
    let class = get_class_no_init(&*thread, &Value::Object(Some(clazz_ref))).await?;
    Ok(Some(Value::from(class.is_jfr_instrumented())))
}

#[intrinsic_method("jdk/jfr/internal/JVM.retransformClasses([Ljava/lang/Class;)V", Any)]
#[expect(
    clippy::too_many_lines,
    reason = "handles JDK 8-17 and JDK 21+ JVMUpcalls.onRetransform dispatch, validation, and redefinition"
)]
pub async fn retransform_classes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(classes_ref) = parameters.pop_reference()? else {
        return Ok(None);
    };
    let mirrors: Vec<Value> = {
        let (_cls, elements) = Value::Object(Some(classes_ref)).as_class_vec_ref()?;
        elements.into_iter().filter(|v| !v.is_null()).collect()
    };
    if mirrors.is_empty() {
        return Ok(None);
    }

    let vm = thread.vm()?;
    let state = JfrState::for_vm(&*vm)?;
    let use_v21_sig = vm.java_class_file_version().major() > JAVA_17.major();
    let on_retransform_sig = if use_v21_sig {
        "onRetransform(JZZLjava/lang/Class;[B)[B"
    } else {
        "onRetransform(JZLjava/lang/Class;[B)[B"
    };

    let mut any_redefined = false;
    for mirror in mirrors {
        let class = get_class_no_init(&*thread, &mirror).await?;
        let base_bytes: Vec<u8> = if let Some(saved) = class.retransform_base_bytes() {
            saved.to_vec()
        } else {
            let mut buf = Vec::new();
            class.class_file().to_bytes(&mut buf)?;
            class.set_retransform_base_bytes(Some(Arc::from(buf.clone())));
            buf
        };

        let trace_id = {
            let mut inner = state.lock()?;
            if class.is_jfr_event_class() {
                inner.track_event_class(&class);
            }
            inner.get_or_assign_class_id(&class)
        };

        let signed: Vec<i8> = base_bytes.iter().map(|&b| b.cast_signed()).collect();
        let old_bytes_val =
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(signed)).await?;

        let call_result = if use_v21_sig {
            thread
                .try_invoke(
                    "jdk/jfr/internal/JVMUpcalls",
                    on_retransform_sig,
                    &[
                        Value::Long(trace_id),
                        Value::from(false),
                        Value::from(false),
                        mirror.clone(),
                        old_bytes_val,
                    ],
                )
                .await
        } else {
            thread
                .try_invoke(
                    "jdk/jfr/internal/JVMUpcalls",
                    on_retransform_sig,
                    &[
                        Value::Long(trace_id),
                        Value::from(false),
                        mirror.clone(),
                        old_bytes_val,
                    ],
                )
                .await
        };

        let Ok(new_bytes_val) = call_result else {
            warn!(
                target: "jfr",
                class = class.name(),
                "JVMUpcalls.onRetransform failed; leaving class uninstrumented"
            );
            continue;
        };
        if new_bytes_val.is_null() {
            continue;
        }
        let Ok(new_bytes) = read_byte_array(&new_bytes_val) else {
            continue;
        };
        if new_bytes == base_bytes {
            continue;
        }
        let Ok(new_cf) = ClassFile::from_bytes(&new_bytes) else {
            warn!(
                target: "jfr",
                class = class.name(),
                "Failed to parse retransformed class bytes"
            );
            continue;
        };
        if let Err(reason) = class.validate_redefinition(&new_cf) {
            warn!(
                target: "jfr",
                class = class.name(),
                reason,
                "Skipping JFR retransform that altered class schema"
            );
            continue;
        }
        class.apply_redefinition(new_cf, None)?;
        class.set_jfr_instrumented(true);
        any_redefined = true;
    }

    if any_redefined {
        thread.invalidate_method_caches()?;
    }
    Ok(None)
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.setConfiguration(Ljava/lang/Class;Ljdk/jfr/internal/event/EventConfiguration;)Z",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn set_configuration<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let config_ref = parameters.pop_reference()?;
    let Some(clazz_ref) = parameters.pop_reference()? else {
        return Ok(Some(Value::from(false)));
    };
    let class = get_class_no_init(&*thread, &Value::Object(Some(clazz_ref))).await?;
    let ok = class
        .set_declared_static_value("eventConfiguration", Value::Object(config_ref))
        .is_ok();
    Ok(Some(Value::from(ok)))
}

#[intrinsic_method(
    "jdk/jfr/internal/JVM.setHandler(Ljava/lang/Class;Ljdk/jfr/internal/handlers/EventHandler;)Z",
    Equal(JAVA_17)
)]
pub async fn set_handler<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handler_ref = parameters.pop_reference()?;
    let Some(clazz_ref) = parameters.pop_reference()? else {
        return Ok(Some(Value::from(false)));
    };
    let class = get_class_no_init(&*thread, &Value::Object(Some(clazz_ref))).await?;
    let ok = class
        .set_declared_static_value("eventHandler", Value::Object(handler_ref))
        .is_ok();
    Ok(Some(Value::from(ok)))
}
