use crate::bounds;
use crate::java::lang::object::hash_code;
use crate::properties;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classfile::{JAVA_8, JAVA_11, JAVA_17, JavaStr};
use ristretto_classloader::{Reference, Value};
use ristretto_gc::Gc;
use ristretto_gc::sync::RwLock;
use ristretto_macros::intrinsic_method;
use ristretto_types::Assignable;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::{ArrayStoreException, IllegalArgumentException};
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::env::consts::OS;
use std::fmt::Debug;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

fn arraycopy_vec<T: Clone + Debug + PartialEq + Send + Sync>(
    source: &Gc<RwLock<Vec<T>>>,
    source_position: usize,
    destination: &Gc<RwLock<Vec<T>>>,
    destination_position: usize,
    length: usize,
) -> Result<()> {
    if Gc::ptr_eq(source, destination) {
        let mut array = source.write();
        arraycopy_within_helper(&mut array, source_position, destination_position, length)
    } else {
        let source = source.read();
        let mut destination = destination.write();
        arraycopy_helper(
            &source,
            source_position,
            &mut destination,
            destination_position,
            length,
        )
    }
}

fn arraycopy_helper<T: Clone>(
    source: &[T],
    source_position: usize,
    destination: &mut [T],
    destination_position: usize,
    length: usize,
) -> Result<()> {
    let source_end = source_position
        .checked_add(length)
        .ok_or_else(|| IllegalArgumentException("source array index out of bounds".to_string()))?;
    let destination_end = destination_position.checked_add(length).ok_or_else(|| {
        IllegalArgumentException("destination array index out of bounds".to_string())
    })?;
    if source_end > source.len() {
        return Err(
            IllegalArgumentException("source array index out of bounds".to_string()).into(),
        );
    }
    if destination_end > destination.len() {
        return Err(
            IllegalArgumentException("destination array index out of bounds".to_string()).into(),
        );
    }
    let source = bounds::range(
        source,
        source_position..source_end,
        "System.arraycopy source",
    )?;
    let destination = bounds::range_mut(
        destination,
        destination_position..destination_end,
        "System.arraycopy destination",
    )?;
    destination.clone_from_slice(source);
    Ok(())
}

fn arraycopy_within_helper<T: Clone>(
    array: &mut [T],
    source_position: usize,
    destination_position: usize,
    length: usize,
) -> Result<()> {
    let source_end = source_position
        .checked_add(length)
        .ok_or_else(|| IllegalArgumentException("source array index out of bounds".to_string()))?;
    let destination_end = destination_position.checked_add(length).ok_or_else(|| {
        IllegalArgumentException("destination array index out of bounds".to_string())
    })?;
    if source_end > array.len() {
        return Err(
            IllegalArgumentException("source array index out of bounds".to_string()).into(),
        );
    }
    if destination_end > array.len() {
        return Err(
            IllegalArgumentException("destination array index out of bounds".to_string()).into(),
        );
    }
    let temp = bounds::range(
        array,
        source_position..source_end,
        "System.arraycopy source",
    )?
    .to_vec();
    let destination = bounds::range_mut(
        array,
        destination_position..destination_end,
        "System.arraycopy destination",
    )?;
    destination.clone_from_slice(&temp);
    Ok(())
}

#[intrinsic_method(
    "java/lang/System.arraycopy(Ljava/lang/Object;ILjava/lang/Object;II)V",
    Any
)]
#[expect(clippy::too_many_lines)]
pub async fn arraycopy<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let length = parameters.pop_int()?;
    let destination_position = parameters.pop_int()?;
    let Some(destination) = parameters.pop_reference()? else {
        return Err(InternalError("destination must be an object".to_string()));
    };
    let source_position = parameters.pop_int()?;
    let Some(source) = parameters.pop_reference()? else {
        return Err(InternalError("source must be an object".to_string()));
    };

    let source_position = usize::try_from(source_position)?;
    let destination_position = usize::try_from(destination_position)?;
    let length = usize::try_from(length)?;

    if Gc::ptr_eq(&source, &destination) {
        let mut guard = source.write();
        match &mut *guard {
            Reference::BooleanArray(array) | Reference::ByteArray(array) => {
                arraycopy_within_helper(array, source_position, destination_position, length)?;
            }
            Reference::CharArray(array) => {
                arraycopy_within_helper(array, source_position, destination_position, length)?;
            }
            Reference::ShortArray(array) => {
                arraycopy_within_helper(array, source_position, destination_position, length)?;
            }
            Reference::IntArray(array) => {
                arraycopy_within_helper(array, source_position, destination_position, length)?;
            }
            Reference::LongArray(array) => {
                arraycopy_within_helper(array, source_position, destination_position, length)?;
            }
            Reference::FloatArray(array) => {
                arraycopy_within_helper(array, source_position, destination_position, length)?;
            }
            Reference::DoubleArray(array) => {
                arraycopy_within_helper(array, source_position, destination_position, length)?;
            }
            Reference::Array(array) => {
                arraycopy_within_helper(
                    &mut array.elements,
                    source_position,
                    destination_position,
                    length,
                )?;
            }
            Reference::Object(_) => {
                return Err(ArrayStoreException("source must be an array".to_string()).into());
            }
        }
    } else {
        let ref_copy = {
            let source_guard = source.read();
            let mut destination_guard = destination.write();
            match (&*source_guard, &mut *destination_guard) {
                (Reference::BooleanArray(src), Reference::BooleanArray(dst))
                | (Reference::ByteArray(src), Reference::ByteArray(dst)) => {
                    arraycopy_helper(src, source_position, dst, destination_position, length)?;
                    None
                }
                (Reference::CharArray(src), Reference::CharArray(dst)) => {
                    arraycopy_helper(src, source_position, dst, destination_position, length)?;
                    None
                }
                (Reference::ShortArray(src), Reference::ShortArray(dst)) => {
                    arraycopy_helper(src, source_position, dst, destination_position, length)?;
                    None
                }
                (Reference::IntArray(src), Reference::IntArray(dst)) => {
                    arraycopy_helper(src, source_position, dst, destination_position, length)?;
                    None
                }
                (Reference::LongArray(src), Reference::LongArray(dst)) => {
                    arraycopy_helper(src, source_position, dst, destination_position, length)?;
                    None
                }
                (Reference::FloatArray(src), Reference::FloatArray(dst)) => {
                    arraycopy_helper(src, source_position, dst, destination_position, length)?;
                    None
                }
                (Reference::DoubleArray(src), Reference::DoubleArray(dst)) => {
                    arraycopy_helper(src, source_position, dst, destination_position, length)?;
                    None
                }
                (Reference::Array(src), Reference::Array(dst)) => {
                    let source_end = source_position.checked_add(length).ok_or_else(|| {
                        IllegalArgumentException("source array index out of bounds".to_string())
                    })?;
                    let destination_end =
                        destination_position.checked_add(length).ok_or_else(|| {
                            IllegalArgumentException(
                                "destination array index out of bounds".to_string(),
                            )
                        })?;
                    if source_end > src.elements.len() {
                        return Err(IllegalArgumentException(
                            "source array index out of bounds".to_string(),
                        )
                        .into());
                    }
                    if destination_end > dst.elements.len() {
                        return Err(IllegalArgumentException(
                            "destination array index out of bounds".to_string(),
                        )
                        .into());
                    }
                    if dst.class.name() == "[Ljava/lang/Object;"
                        || Arc::ptr_eq(&src.class, &dst.class)
                    {
                        arraycopy_helper(
                            &src.elements,
                            source_position,
                            &mut dst.elements,
                            destination_position,
                            length,
                        )?;
                        None
                    } else {
                        let slice = bounds::range(
                            &src.elements,
                            source_position..source_end,
                            "System.arraycopy source",
                        )?
                        .to_vec();
                        Some((src.class.clone(), dst.class.clone(), slice))
                    }
                }
                _ => {
                    return Err(ArrayStoreException(
                        "source and destination must be arrays of compatible types".to_string(),
                    )
                    .into());
                }
            }
        };

        if let Some((src_class, dst_class, slice)) = ref_copy {
            let bulk_assignable = dst_class.is_assignable_from(&thread, &src_class).await?;
            if bulk_assignable {
                let mut destination_guard = destination.write();
                if let Reference::Array(dst) = &mut *destination_guard {
                    let dest_slice = bounds::range_mut(
                        &mut dst.elements,
                        destination_position..(destination_position + slice.len()),
                        "System.arraycopy destination",
                    )?;
                    dest_slice.clone_from_slice(&slice);
                }
            } else {
                let component_name = JavaStr::cow_from_str(dst_class.array_component_type());
                let dst_component = thread
                    .load_referenced_class(&dst_class, &component_name)
                    .await?;
                let mut valid_count = 0usize;
                let mut store_error: Option<String> = None;
                for element in &slice {
                    if let Value::Object(Some(obj_ref)) = element {
                        let (prim_array_name, elem_class) = {
                            let guard = obj_ref.read();
                            match &*guard {
                                Reference::Array(arr) => (None, Some(arr.class.clone())),
                                Reference::Object(obj) => (None, Some(obj.class().clone())),
                                _ => (Some(guard.class_name()?.clone()), None),
                            }
                        };
                        let elem_class = if let Some(class) = elem_class {
                            class
                        } else {
                            let name = prim_array_name.ok_or_else(|| {
                                InternalError("missing array class name".to_string())
                            })?;
                            thread.class(&name).await?
                        };
                        if !dst_component
                            .is_assignable_from(&thread, &elem_class)
                            .await?
                        {
                            store_error = Some(elem_class.name().replace('/', "."));
                            break;
                        }
                    }
                    valid_count += 1;
                }
                if valid_count > 0 {
                    let mut destination_guard = destination.write();
                    if let Reference::Array(dst) = &mut *destination_guard {
                        let dest_slice = bounds::range_mut(
                            &mut dst.elements,
                            destination_position..(destination_position + valid_count),
                            "System.arraycopy destination",
                        )?;
                        let src_prefix =
                            bounds::range(&slice, 0..valid_count, "System.arraycopy valid prefix")?;
                        dest_slice.clone_from_slice(src_prefix);
                    }
                }
                if let Some(elem_name) = store_error {
                    return Err(ArrayStoreException(format!(
                        "arraycopy: element type mismatch: can not cast {elem_name} to component type of {}",
                        dst_class.name()
                    ))
                    .into());
                }
            }
        }
    }

    Ok(None)
}

#[intrinsic_method("java/lang/System.allowSecurityManager()Z", Any)]
pub fn allow_security_manager<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("java/lang/System.currentTimeMillis()J", Any)]
pub fn current_time_millis<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let now = SystemTime::now();
    let duration = now
        .duration_since(UNIX_EPOCH)
        .map_err(|error| InternalError(error.to_string()))?;
    let time = i64::try_from(duration.as_millis())?;
    Ok(Some(Value::Long(time)))
}

#[intrinsic_method(
    "java/lang/System.getSecurityManager()Ljava/lang/SecurityManager;",
    Any
)]
pub fn get_security_manager<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // The SecurityManager is not supported in Ristretto.
    //
    // NOTE: This is not a native method in any version of Java.  This is here to prevent the JVM
    // from initializing the SecurityManager class in System.initPhase1() prior to the module layer
    // being initialized in System.initPhase2(). This is necessary because the SecurityManager
    // class is loaded when System.getProperty() is called, which in turn calls this method and
    // attempts to initialize the field class.
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method("java/lang/System.identityHashCode(Ljava/lang/Object;)I", Any)]
pub fn identity_hash_code<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop()?;
    if value.is_null() {
        return Ok(Some(Value::Int(0)));
    }
    parameters.push(value);
    hash_code(thread, parameters)
}

#[intrinsic_method(
    "java/lang/System.initProperties(Ljava/util/Properties;)Ljava/util/Properties;",
    LessThanOrEqual(JAVA_11)
)]
/// Mechanism for initializing properties for Java versions <= 11
pub async fn init_properties<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let properties = parameters.pop()?;
    let properties_class = thread.class("java.util.Properties").await?;
    let set_property_method = properties_class.resolve_method(
        "setProperty",
        "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/Object;",
    )?;
    let receiver_class = properties.as_object_ref()?.class().clone();
    let set_property_method = receiver_class.select_concrete_method(&set_property_method)?;
    let system_properties = &mut properties::system(&thread).await?;

    for (key, value) in system_properties.iter() {
        let key = key.to_object(&thread).await?;
        let value = value.clone();
        let parameters = vec![properties.clone(), key, value];
        thread
            .execute(
                &set_property_method.declaring_class,
                &set_property_method.method,
                &parameters,
            )
            .await?;
    }
    // Configuration properties model command-line -D options. Install them after the platform
    // defaults so they are visible through System.getProperty and override default values, as they
    // do in HotSpot. Java 17+ receives these through SystemProps$Raw.vmProperties instead.
    for (key, value) in thread.vm()?.system_properties() {
        let key = key.to_object(&thread).await?;
        let value = value.to_object(&thread).await?;
        let parameters = vec![properties.clone(), key, value];
        thread
            .execute(
                &set_property_method.declaring_class,
                &set_property_method.method,
                &parameters,
            )
            .await?;
    }
    Ok(Some(properties))
}

#[intrinsic_method(
    "java/lang/System.mapLibraryName(Ljava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn map_library_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let library_name = object.as_string()?;
    let library_file_name = match OS {
        "macos" => ["lib", &library_name, ".dylib"].concat(),
        "windows" => [&library_name, ".dll"].concat(),
        _ => ["lib", &library_name, ".so"].concat(),
    };
    let library_name = library_file_name.to_object(&thread).await?;
    Ok(Some(library_name))
}

#[intrinsic_method("java/lang/System.nanoTime()J", Any)]
pub fn nano_time<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let time = ristretto_gc::clock::monotonic_time_ns()
        .ok_or_else(|| InternalError("monotonic clock unavailable".to_owned()))?;
    // Java nanoTime has an arbitrary epoch and signed wrapping subtraction.
    Ok(Some(Value::Long(time.cast_signed())))
}

#[intrinsic_method("java/lang/System.registerNatives()V", Any)]
pub async fn register_natives<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;

    if vm.java_major_version() <= JAVA_8.java() {
        thread
            .invoke("java.lang.System", "setJavaLangAccess()V", &[] as &[Value])
            .await?;
    }

    if vm.java_major_version() <= JAVA_17.java() {
        // Force the initialization of the system properties; this is required because no security
        // manager is installed and when System::initPhase1() is called, the resulting call chain:
        //
        // System::initPhase1()
        //   System::setJavaLangAccess()
        //     SharedSecrets::<clinit>()
        //       MethodHandles::<clinit>()
        //         MethodHandleStatics::<clinit>()
        //           GetPropertyAction.privilegedGetProperties()
        //             System::getProperties()
        //
        // will eventually call System::getProperty() which fails if this is not initialized.
        thread
            .invoke(
                "java.lang.System",
                "setProperties(Ljava/util/Properties;)V",
                &[Value::Object(None)],
            )
            .await?;
    }

    Ok(None)
}

#[intrinsic_method("java/lang/System.setIn0(Ljava/io/InputStream;)V", Any)]
pub async fn set_in_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let input_stream = parameters.pop_reference()?;
    let system = thread.class("java.lang.System").await?;
    let value = Value::Object(input_stream);
    system.set_static_value_unchecked("in", value)?;
    Ok(None)
}

#[intrinsic_method("java/lang/System.setOut0(Ljava/io/PrintStream;)V", Any)]
pub async fn set_out_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let print_stream = parameters.pop_reference()?;
    let system = thread.class("java.lang.System").await?;
    let value = Value::Object(print_stream);
    system.set_static_value_unchecked("out", value)?;
    Ok(None)
}

#[intrinsic_method("java/lang/System.setErr0(Ljava/io/PrintStream;)V", Any)]
pub async fn set_err_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let print_stream = parameters.pop_reference()?;
    let system = thread.class("java.lang.System").await?;
    let value = Value::Object(print_stream);
    system.set_static_value_unchecked("err", value)?;
    Ok(None)
}

#[intrinsic_method(
    "java/lang/System.setSecurityManager(Ljava/lang/SecurityManager;)V",
    Any
)]
pub fn set_security_manager<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // The SecurityManager is not supported in Ristretto.
    Err(InternalError(
        "SecurityManager is not supported".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    use ristretto_gc::GarbageCollector;
    use ristretto_types::Error::JavaError;

    async fn reference_array<T: Thread + 'static>(
        thread: &Arc<T>,
        name: &str,
        elements: Vec<Value>,
    ) -> Result<Value> {
        let class = thread.class(name).await?;
        Ok(Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::try_from((class, elements))?,
        ))
    }

    #[tokio::test]
    async fn test_arraycopy_covariant_reference_arrays() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let first = "first".to_object(&thread).await?;
        let second = "second".to_object(&thread).await?;
        let source = reference_array(
            &thread,
            "[Ljava/lang/String;",
            vec![first.clone(), second.clone()],
        )
        .await?;
        let destination = reference_array(
            &thread,
            "[Ljava/lang/CharSequence;",
            vec![Value::Object(None); 3],
        )
        .await?;
        arraycopy(
            thread,
            Parameters::new(vec![
                source,
                Value::Int(0),
                destination.clone(),
                Value::Int(1),
                Value::Int(2),
            ]),
        )
        .await?;
        let (_, elements) = destination.as_class_vec_ref()?;
        assert_eq!(&*elements, &[Value::Object(None), first, second]);
        Ok(())
    }

    #[tokio::test]
    async fn test_arraycopy_narrowing_preserves_valid_prefix() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let string = "copied".to_object(&thread).await?;
        let unchanged = "unchanged".to_object(&thread).await?;
        let object = Value::new_object(
            vm.garbage_collector(),
            Reference::Object(ristretto_classloader::Object::new(
                thread.class("java/lang/Object").await?,
            )?),
        );
        let source = reference_array(
            &thread,
            "[Ljava/lang/Object;",
            vec![Value::Object(None), string.clone(), object],
        )
        .await?;
        let destination =
            reference_array(&thread, "[Ljava/lang/String;", vec![unchanged.clone(); 3]).await?;
        let result = arraycopy(
            thread,
            Parameters::new(vec![
                source,
                Value::Int(0),
                destination.clone(),
                Value::Int(0),
                Value::Int(3),
            ]),
        )
        .await;
        assert!(matches!(result, Err(JavaError(ArrayStoreException(_)))));
        let (_, elements) = destination.as_class_vec_ref()?;
        assert_eq!(&*elements, &[Value::Object(None), string, unchanged]);
        Ok(())
    }

    #[tokio::test]
    async fn test_arraycopy_nested_and_primitive_array_elements() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let nested = reference_array(&thread, "[Ljava/lang/String;", vec![]).await?;
        let primitive = Value::new_object(vm.garbage_collector(), Reference::from(vec![1_i32]));
        let source = reference_array(
            &thread,
            "[Ljava/lang/Object;",
            vec![nested.clone(), primitive.clone()],
        )
        .await?;
        let destination = reference_array(
            &thread,
            "[Ljava/lang/Cloneable;",
            vec![Value::Object(None); 2],
        )
        .await?;
        arraycopy(
            thread.clone(),
            Parameters::new(vec![
                source.clone(),
                Value::Int(0),
                destination.clone(),
                Value::Int(0),
                Value::Int(2),
            ]),
        )
        .await?;
        {
            let (_, elements) = destination.as_class_vec_ref()?;
            assert_eq!(&*elements, &[nested.clone(), primitive]);
        }
        let destination = reference_array(
            &thread,
            "[[Ljava/lang/Object;",
            vec![Value::Object(None); 2],
        )
        .await?;
        let result = arraycopy(
            thread,
            Parameters::new(vec![
                source,
                Value::Int(0),
                destination.clone(),
                Value::Int(0),
                Value::Int(2),
            ]),
        )
        .await;
        assert!(matches!(result, Err(JavaError(ArrayStoreException(_)))));
        let (_, elements) = destination.as_class_vec_ref()?;
        assert_eq!(&*elements, &[nested, Value::Object(None)]);
        Ok(())
    }

    #[tokio::test]
    async fn test_arraycopy_rejects_nonarrays_and_mismatched_primitive_arrays() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let object = "not an array".to_object(&thread).await?;
        let ints = Value::new_object(vm.garbage_collector(), Reference::from(vec![1_i32]));
        let longs = Value::new_object(vm.garbage_collector(), Reference::from(vec![1_i64]));
        for (source, destination) in [(object.clone(), object), (ints, longs)] {
            let result = arraycopy(
                thread.clone(),
                Parameters::new(vec![
                    source,
                    Value::Int(0),
                    destination,
                    Value::Int(0),
                    Value::Int(1),
                ]),
            )
            .await;
            assert!(matches!(result, Err(JavaError(ArrayStoreException(_)))));
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_arraycopy_reference_bounds_leave_destination_unchanged() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let source =
            reference_array(&thread, "[Ljava/lang/Object;", vec![Value::Object(None)]).await?;
        let initial = "initial".to_object(&thread).await?;
        let destination =
            reference_array(&thread, "[Ljava/lang/String;", vec![initial.clone()]).await?;
        for (source_position, destination_position) in [(1, 0), (0, 1)] {
            let result = arraycopy(
                thread.clone(),
                Parameters::new(vec![
                    source.clone(),
                    Value::Int(source_position),
                    destination.clone(),
                    Value::Int(destination_position),
                    Value::Int(1),
                ]),
            )
            .await;
            assert!(matches!(
                result,
                Err(JavaError(IllegalArgumentException(_)))
            ));
            let (_, elements) = destination.as_class_vec_ref()?;
            assert_eq!(&*elements, std::slice::from_ref(&initial));
        }
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_basic_copy() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3, 4, 5]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0, 0, 0]));

        arraycopy_vec(&source, 0, &destination, 0, 3)?;
        let destination = destination.read();

        assert_eq!(destination.first(), Some(&1));
        assert_eq!(destination.get(1), Some(&2));
        assert_eq!(destination.get(2), Some(&3));
        assert_eq!(destination.get(3), Some(&0)); // Unchanged
        assert_eq!(destination.get(4), Some(&0)); // Unchanged
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_offset_copy() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3, 4, 5]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0, 0, 0]));

        // Copy from source[1..3] to destination[2..4]
        arraycopy_vec(&source, 1, &destination, 2, 2)?;
        let destination = destination.read();

        assert_eq!(destination.first(), Some(&0)); // Unchanged
        assert_eq!(destination.get(1), Some(&0)); // Unchanged
        assert_eq!(destination.get(2), Some(&2)); // source[1]
        assert_eq!(destination.get(3), Some(&3)); // source[2]
        assert_eq!(destination.get(4), Some(&0)); // Unchanged
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_full_array_copy() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![10, 20, 30]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0]));

        arraycopy_vec(&source, 0, &destination, 0, 3)?;
        let destination = destination.read();

        assert_eq!(destination.first(), Some(&10));
        assert_eq!(destination.get(1), Some(&20));
        assert_eq!(destination.get(2), Some(&30));
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_zero_length() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0]));

        arraycopy_vec(&source, 0, &destination, 0, 0)?;
        let destination = destination.read();

        // Nothing should be copied
        assert_eq!(destination.first(), Some(&0));
        assert_eq!(destination.get(1), Some(&0));
        assert_eq!(destination.get(2), Some(&0));
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_single_element() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![42]));
        let destination = Gc::new(&collector, RwLock::new(vec![0]));

        arraycopy_vec(&source, 0, &destination, 0, 1)?;
        let destination = destination.read();

        assert_eq!(destination.first(), Some(&42));
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_copy_to_end() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3, 4, 5]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0, 0, 0]));

        // Copy last 2 elements of source to last 2 positions of destination
        arraycopy_vec(&source, 3, &destination, 3, 2)?;
        let destination = destination.read();

        assert_eq!(destination.first(), Some(&0)); // Unchanged
        assert_eq!(destination.get(1), Some(&0)); // Unchanged
        assert_eq!(destination.get(2), Some(&0)); // Unchanged
        assert_eq!(destination.get(3), Some(&4)); // source[3]
        assert_eq!(destination.get(4), Some(&5)); // source[4]
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_overlapping_arrays_different_objects() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3, 4, 5]));
        let destination = Gc::new(&collector, RwLock::new(vec![10, 11, 12, 13, 14]));

        // This should work fine since they're different arrays
        arraycopy_vec(&source, 1, &destination, 0, 3)?;
        let destination = destination.read();

        assert_eq!(destination.first(), Some(&2)); // source[1]
        assert_eq!(destination.get(1), Some(&3)); // source[2]
        assert_eq!(destination.get(2), Some(&4)); // source[3]
        assert_eq!(destination.get(3), Some(&13)); // Unchanged
        assert_eq!(destination.get(4), Some(&14)); // Unchanged
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_source_bounds_error() {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0, 0, 0]));

        // Try to copy 3 elements starting from position 2 (would need source[2,3,4] but only have [0,1,2])
        let result = arraycopy_vec(&source, 2, &destination, 0, 2);
        assert!(result.is_err());
        assert!(matches!(
            result,
            Err(JavaError(IllegalArgumentException(message))) if message.clone().contains("source array index out of bounds")
        ));
    }

    #[test]
    fn test_arraycopy_vec_destination_bounds_error() {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3, 4, 5]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0]));

        // Try to copy 3 elements to position 1 (would need dest[1,2,3] but only have [0,1,2])
        let result = arraycopy_vec(&source, 0, &destination, 1, 3);
        assert!(matches!(
            result,
            Err(JavaError(IllegalArgumentException(message))) if message.clone().contains("destination array index out of bounds")
        ));
    }

    #[test]
    fn test_arraycopy_vec_source_position_out_of_bounds() {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0]));

        // Try to start copying from position 3 (doesn't exist)
        let result = arraycopy_vec(&source, 3, &destination, 0, 1);
        assert!(result.is_err());
        assert!(matches!(
            result,
            Err(JavaError(IllegalArgumentException(message))) if message.clone().contains("source array index out of bounds")
        ));
    }

    #[test]
    fn test_arraycopy_vec_destination_position_out_of_bounds() {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0]));

        // Try to start copying to position 3 (doesn't exist)
        let result = arraycopy_vec(&source, 0, &destination, 3, 1);
        assert!(result.is_err());
        assert!(matches!(
            result,
            Err(JavaError(IllegalArgumentException(message))) if message.clone().contains("destination array index out of bounds")
        ));
    }

    #[test]
    fn test_arraycopy_vec_exact_boundary() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0]));

        // Copy exactly to the boundary; should work
        arraycopy_vec(&source, 0, &destination, 0, 3)?;
        let destination = destination.read();

        assert_eq!(destination.first(), Some(&1));
        assert_eq!(destination.get(1), Some(&2));
        assert_eq!(destination.get(2), Some(&3));
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_empty_arrays() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(Vec::<i32>::new()));
        let destination = Gc::new(&collector, RwLock::new(Vec::<i32>::new()));

        // Copying 0 elements from empty arrays should work
        arraycopy_vec(&source, 0, &destination, 0, 0)?;
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_empty_source_error() {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(Vec::<i32>::new()));
        let destination = Gc::new(&collector, RwLock::new(vec![0]));

        // Try to copy from empty array
        let result = arraycopy_vec(&source, 0, &destination, 0, 1);
        assert!(matches!(
            result,
            Err(JavaError(IllegalArgumentException(message))) if message.clone().contains("source array index out of bounds")
        ));
    }

    #[test]
    fn test_arraycopy_vec_empty_destination_error() {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1]));
        let destination = Gc::new(&collector, RwLock::new(Vec::<i32>::new()));

        // Try to copy to empty array
        let result = arraycopy_vec(&source, 0, &destination, 0, 1);
        assert!(matches!(
            result,
            Err(JavaError(IllegalArgumentException(message))) if message.clone().contains("destination array index out of bounds")
        ));
    }

    #[test]
    fn test_arraycopy_vec_string_copy() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(
            &collector,
            RwLock::new(vec![
                "hello".to_string(),
                "world".to_string(),
                "test".to_string(),
            ]),
        );
        let destination = Gc::new(
            &collector,
            RwLock::new(vec![String::new(), String::new(), String::new()]),
        );

        arraycopy_vec(&source, 0, &destination, 0, 2)?;
        let destination = destination.read();

        assert_eq!(destination.first(), Some(&"hello".to_string()));
        assert_eq!(destination.get(1), Some(&"world".to_string()));
        assert_eq!(destination.get(2), Some(&String::new())); // Unchanged
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_large_copy() -> Result<()> {
        let collector = GarbageCollector::new();
        let source_data: Vec<i32> = (0..1000).collect();
        let dest_data: Vec<i32> = vec![0; 1000];

        let source = Gc::new(&collector, RwLock::new(source_data));
        let destination = Gc::new(&collector, RwLock::new(dest_data));

        arraycopy_vec(&source, 100, &destination, 200, 500)?;
        let destination = destination.read();

        // Verify first few and last few elements
        assert_eq!(destination.get(200), Some(&100));
        assert_eq!(destination.get(201), Some(&101));
        assert_eq!(destination.get(699), Some(&599)); // 200 + 500 - 1

        // Verify boundaries weren't affected
        assert_eq!(destination.get(199), Some(&0)); // Before copy region
        assert_eq!(destination.get(700), Some(&0)); // After copy region
        Ok(())
    }

    #[tokio::test]
    async fn test_allow_security_manager() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = allow_security_manager(thread, Parameters::default())?;
        assert_eq!(Some(Value::from(false)), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_security_manager() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_security_manager(thread, Parameters::default())?;
        assert_eq!(Some(Value::Object(None)), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_current_time_millis_retains_wall_clock_epoch() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let before = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| InternalError(error.to_string()))?
            .as_millis();
        let actual = current_time_millis(thread, Parameters::default())?
            .expect("currentTimeMillis result")
            .as_i64()?;
        let after = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| InternalError(error.to_string()))?
            .as_millis();
        let actual = u128::try_from(actual)?;
        assert!(before <= actual && actual <= after);
        Ok(())
    }

    #[tokio::test]
    async fn test_nano_time() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let before = ristretto_gc::clock::monotonic_time_ns().expect("clock available");
        let result = nano_time(thread.clone(), Parameters::default())?;
        let time = result.expect("nanoTime result").as_i64()?.cast_unsigned();
        let after = ristretto_gc::clock::monotonic_time_ns().expect("clock available");
        assert!(before <= time && time <= after);
        let later = nano_time(thread, Parameters::default())?
            .expect("nanoTime result")
            .as_i64()?
            .cast_unsigned();
        assert!(later >= time);
        Ok(())
    }

    #[tokio::test]
    async fn test_set_security_manager() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = set_security_manager(thread, Parameters::default());
        assert!(result.is_err());
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_overlapping_same_array_forward_shift() -> Result<()> {
        let collector = GarbageCollector::new();
        // Test shifting elements to the right within the same array (like StringBuilder insert)
        let array = Gc::new(
            &collector,
            RwLock::new(vec!['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j']),
        );

        // Shift "cdef" to the right by 2 positions to make room for insertion
        // This simulates what StringBuilder does when inserting text
        arraycopy_vec(&array, 2, &array, 4, 4)?;
        let array = array.read();

        assert_eq!(array.first(), Some(&'a')); // Unchanged
        assert_eq!(array.get(1), Some(&'b')); // Unchanged
        assert_eq!(array.get(2), Some(&'c')); // Original position
        assert_eq!(array.get(3), Some(&'d')); // Original position
        assert_eq!(array.get(4), Some(&'c')); // Shifted from position 2
        assert_eq!(array.get(5), Some(&'d')); // Shifted from position 3
        assert_eq!(array.get(6), Some(&'e')); // Shifted from position 4
        assert_eq!(array.get(7), Some(&'f')); // Shifted from position 5
        assert_eq!(array.get(8), Some(&'i')); // Unchanged
        assert_eq!(array.get(9), Some(&'j')); // Unchanged
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_overlapping_same_array_backward_shift() -> Result<()> {
        let collector = GarbageCollector::new();
        // Test shifting elements to the left within the same array
        let array = Gc::new(
            &collector,
            RwLock::new(vec!['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h']),
        );

        // Shift "cdefgh" to the left by 1 position
        arraycopy_vec(&array, 2, &array, 1, 6)?;
        let array = array.read();

        assert_eq!(array.first(), Some(&'a')); // Unchanged
        assert_eq!(array.get(1), Some(&'c')); // Shifted from position 2
        assert_eq!(array.get(2), Some(&'d')); // Shifted from position 3
        assert_eq!(array.get(3), Some(&'e')); // Shifted from position 4
        assert_eq!(array.get(4), Some(&'f')); // Shifted from position 5
        assert_eq!(array.get(5), Some(&'g')); // Shifted from position 6
        assert_eq!(array.get(6), Some(&'h')); // Shifted from position 7
        assert_eq!(array.get(7), Some(&'h')); // Original value still here
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_non_overlapping_same_array() -> Result<()> {
        let collector = GarbageCollector::new();
        // Test copying within the same array but with non-overlapping regions
        let array = Gc::new(&collector, RwLock::new(vec![1, 2, 3, 4, 5, 6, 7, 8]));

        // Copy first 3 elements to positions 5-7 (no overlap)
        arraycopy_vec(&array, 0, &array, 5, 3)?;
        let array = array.read();

        assert_eq!(array.first(), Some(&1)); // Unchanged
        assert_eq!(array.get(1), Some(&2)); // Unchanged
        assert_eq!(array.get(2), Some(&3)); // Unchanged
        assert_eq!(array.get(3), Some(&4)); // Unchanged
        assert_eq!(array.get(4), Some(&5)); // Unchanged
        assert_eq!(array.get(5), Some(&1)); // Copied from position 0
        assert_eq!(array.get(6), Some(&2)); // Copied from position 1
        assert_eq!(array.get(7), Some(&3)); // Copied from position 2
        Ok(())
    }
}
