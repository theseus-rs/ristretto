use crate::java::lang::class;
use crate::jdk::internal::reflect::nativeconstructoraccessorimpl::{
    validate_and_encode_arguments, validate_arguments_in_place,
};
use ristretto_classfile::MethodAccessFlags;
use ristretto_classfile::VersionSpecification::Between;
use ristretto_classfile::{JAVA_11, JAVA_21, JAVA_24};
use ristretto_classloader::{Class, POLYMORPHIC_METHODS, ResolvedMethod, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{
    Assignable, Error, JavaError, Parameters, Result, Thread, VM, method_resolution,
};
use std::sync::Arc;

/// Invoke the target after Method.invoke has checked access and setAccessible permissions.
/// The accessor can hold the root Method, whose override flag differs from the checked copy.
#[intrinsic_method(
    "jdk/internal/reflect/NativeMethodAccessorImpl.invoke0(Ljava/lang/reflect/Method;Ljava/lang/Object;[Ljava/lang/Object;)Ljava/lang/Object;",
    Between(JAVA_11, JAVA_21)
)]
#[expect(
    clippy::too_many_lines,
    reason = "reflective method invocation resolves slot, validates receiver and arguments, and dispatches"
)]
pub async fn invoke_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let args = parameters.pop()?;
    let object = parameters.pop()?;
    let method_obj = parameters.pop()?;
    let (name_val, class_object, parameter_types, return_type, modifiers, slot) = {
        let method = method_obj.as_object_ref()?;
        let parameter_types: Vec<Value> = method.value("parameterTypes")?.try_into()?;
        let slot = method
            .value("slot")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .and_then(|s| usize::try_from(s).ok());
        (
            method.value("name")?,
            method.value("clazz")?,
            parameter_types,
            method.value("returnType")?,
            method.value("modifiers")?.as_i32()?,
            slot,
        )
    };
    let access_flags = MethodAccessFlags::from_bits_truncate(u16::try_from(modifiers)?);
    let is_static = access_flags.contains(MethodAccessFlags::STATIC);

    // Fetch declaring class once (without running `<clinit>` yet so receiver and argument
    // validation strictly precede class initialization per HotSpot `Reflection::invoke`).
    let declaring_class = class::get_class_no_init(&thread, &class_object).await?;

    // Per JDK conformance (HotSpot `Reflection::invoke`), non-static receiver nullness and
    // declaring-class assignability must be validated BEFORE argument validation and `<clinit>`.
    let receiver_class = if is_static {
        None
    } else {
        if object.is_null() {
            return Err(JavaError::NullPointerException(None).into());
        }
        let receiver_class = method_resolution::receiver_class(thread.as_ref(), &object).await?;
        if !declaring_class
            .is_assignable_from(thread.as_ref(), &receiver_class)
            .await?
        {
            return Err(JavaError::IllegalArgumentException(
                "object is not an instance of declaring class".to_string(),
            )
            .into());
        }
        Some(receiver_class)
    };

    // Build argument buffer reserving slot 0 for the receiver on non-static invocations to avoid
    // an extra `Vec::insert(0, object)` shift after validation.
    let mut raw_args: Vec<Value> = if args.is_null() {
        Vec::new()
    } else {
        args.try_into()?
    };

    // Fast path: resolve the target `Arc<Method>` in O(1) via `Method.slot` when available and
    // consistent with parameter arity, skipping descriptor string formatting and MethodSet hashing.
    let slot_method = slot
        .and_then(|idx| declaring_class.method_at(idx))
        .filter(|m| m.parameters().len() == parameter_types.len());

    let (method, is_void, return_type_class) = if let Some(slot_method) = slot_method {
        // Verify name match against synthetic/hand-built `Method` objects in tests.
        let name_matches = name_val.as_string().is_ok_and(|n| n == slot_method.name());
        if name_matches {
            validate_arguments_in_place(&thread, &parameter_types, &mut raw_args).await?;
            let return_type_class = class::get_class_no_init(&thread, &return_type).await?;
            let is_void = return_type_class.name() == "void";
            (slot_method, is_void, return_type_class)
        } else {
            let name = name_val.as_string()?;
            let method_parameters =
                validate_and_encode_arguments(&thread, &parameter_types, &mut raw_args).await?;
            let return_type_class = class::get_class_no_init(&thread, &return_type).await?;
            let is_void = return_type_class.name() == "void";
            let return_type_descriptor = Class::convert_to_descriptor(return_type_class.name());
            let descriptor = ["(", &method_parameters, ")", &return_type_descriptor].concat();
            let method = declaring_class.try_get_method(&name, &descriptor)?;
            (method, is_void, return_type_class)
        }
    } else {
        let name = name_val.as_string()?;
        let method_parameters =
            validate_and_encode_arguments(&thread, &parameter_types, &mut raw_args).await?;
        let return_type_class = class::get_class_no_init(&thread, &return_type).await?;
        let is_void = return_type_class.name() == "void";
        let return_type_descriptor = Class::convert_to_descriptor(return_type_class.name());
        let descriptor = ["(", &method_parameters, ")", &return_type_descriptor].concat();
        let method = declaring_class.try_get_method(&name, &descriptor)?;
        (method, is_void, return_type_class)
    };

    // Only run `<clinit>` when the declaring class is not already initialized.
    let class = if declaring_class.is_initialized()? {
        declaring_class
    } else {
        class::get_class(&thread, &class_object).await?
    };
    let resolved = ResolvedMethod {
        declaring_class: class,
        method,
    };
    let target = if let Some(receiver_class) = receiver_class {
        let owner = resolved.declaring_class.name();
        let mname = resolved.method.name();
        if (owner == "java/lang/invoke/VarHandle" || matches!(mname, "invoke" | "invokeExact"))
            && POLYMORPHIC_METHODS.contains_key(&(owner, mname))
        {
            return invoke_polymorphic_placeholder(
                thread.as_ref(),
                owner,
                mname,
                return_type_class.name(),
                &raw_args,
            )
            .await;
        }
        raw_args.insert(0, object);
        receiver_class.select_concrete_method(&resolved)?
    } else {
        resolved
    };
    let result = execute_and_wrap(thread.as_ref(), &target, &raw_args).await?;

    // For void methods, return null (as Object). For primitive return types, box the result
    // because Method.invoke() always returns Object in Java.
    if is_void {
        Ok(Some(Value::Object(None)))
    } else if let Some(value) = result {
        let boxed = box_return_value(thread.as_ref(), return_type_class.name(), value).await?;
        Ok(Some(boxed))
    } else {
        Ok(None)
    }
}

async fn execute_and_wrap<T: Thread + 'static>(
    thread: &T,
    target: &ResolvedMethod,
    arguments: &[Value],
) -> Result<Option<Value>> {
    match thread
        .execute(&target.declaring_class, &target.method, arguments)
        .await
    {
        Ok(value) => Ok(value),
        Err(Error::Throwable(cause)) => Err(wrap_invocation_target_exception(thread, cause).await),
        Err(Error::JavaError(java_error)) => {
            let class_name = java_error.class_name().replace('.', "/");
            let message = java_error.message();
            let cause = if message.is_empty() {
                thread.object(&class_name, "", &[]).await?
            } else {
                let message_value = thread.intern_string(&message).await?;
                thread
                    .object(&class_name, "Ljava/lang/String;", &[message_value])
                    .await?
            };
            Err(wrap_invocation_target_exception(thread, cause).await)
        }
        Err(error) => Err(error),
    }
}

async fn wrap_invocation_target_exception<T: Thread + 'static>(thread: &T, cause: Value) -> Error {
    match thread
        .object(
            "java/lang/reflect/InvocationTargetException",
            "Ljava/lang/Throwable;",
            &[cause],
        )
        .await
    {
        Ok(wrapper) => Error::Throwable(wrapper),
        Err(error) => error,
    }
}

async fn box_return_value<T: Thread + 'static>(
    thread: &T,
    return_type: &str,
    value: Value,
) -> Result<Value> {
    let (wrapper_class, descriptor) = match return_type {
        "boolean" => ("java/lang/Boolean", "(Z)Ljava/lang/Boolean;"),
        "byte" => ("java/lang/Byte", "(B)Ljava/lang/Byte;"),
        "char" => ("java/lang/Character", "(C)Ljava/lang/Character;"),
        "short" => ("java/lang/Short", "(S)Ljava/lang/Short;"),
        "int" => ("java/lang/Integer", "(I)Ljava/lang/Integer;"),
        "long" => ("java/lang/Long", "(J)Ljava/lang/Long;"),
        "float" => ("java/lang/Float", "(F)Ljava/lang/Float;"),
        "double" => ("java/lang/Double", "(D)Ljava/lang/Double;"),
        _ => return Ok(value),
    };
    let class = thread.class(wrapper_class).await?;
    let method = class.try_get_method("valueOf", descriptor)?;
    let boxed = thread.execute(&class, &method, &[value]).await?;
    Ok(boxed.unwrap_or_else(Value::null))
}

async fn invoke_polymorphic_placeholder<T: Thread + 'static>(
    thread: &T,
    owner: &str,
    name: &str,
    return_type: &str,
    arguments: &[Value],
) -> Result<Option<Value>> {
    // Reflection invokes the declared Object[] placeholder without a typed call site.
    let [argument] = arguments else {
        return Err(
            JavaError::IllegalArgumentException("wrong number of arguments".to_string()).into(),
        );
    };
    if !argument.is_null()
        && !matches!(
            &*argument.as_reference()?,
            ristretto_classloader::FlatReference::Array(_)
        )
    {
        return Err(
            JavaError::IllegalArgumentException("argument type mismatch".to_string()).into(),
        );
    }
    let (cause, message) = if owner == "java/lang/invoke/MethodHandle" {
        (
            "java/lang/UnsupportedOperationException",
            format!("MethodHandle.{name} cannot be invoked reflectively"),
        )
    } else if thread.vm()?.java_major_version() >= JAVA_24.java() {
        (
            "java/lang/UnsupportedOperationException",
            "VarHandle access mode methods cannot be invoked reflectively".to_string(),
        )
    } else {
        let ty = return_type.replace('/', ".");
        (
            "java/lang/UnsatisfiedLinkError",
            format!("'{ty} java.lang.invoke.VarHandle.{name}(java.lang.Object[])'"),
        )
    };
    let message = thread.intern_string(&message).await?;
    let cause = thread
        .object(cause, "Ljava/lang/String;", &[message])
        .await?;
    let wrapper = thread
        .object(
            "java/lang/reflect/InvocationTargetException",
            "Ljava/lang/Throwable;",
            &[cause],
        )
        .await?;
    Err(Error::Throwable(wrapper))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ristretto_classloader::Reference;
    use ristretto_types::JavaObject;
    use std::future::Future;

    pub async fn invoke_test<F: Future<Output = Result<Option<Value>>>>(
        invoke: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let integer_class = thread.class("java/lang/Integer").await?;
        let integer_class_object = integer_class.to_object(&thread).await?;

        let method_name = "valueOf".to_object(&thread).await?;
        let class_array = thread.class("[Ljava/lang/Class;").await?;
        let string_class = thread.class("java/lang/String").await?;
        let string_class_object = string_class.to_object(&thread).await?;
        let reference =
            Reference::try_from((class_array.clone(), vec![string_class_object.clone()]))?;
        let arguments = Value::new_object(vm.garbage_collector(), reference);

        let method = vm
            .invoke(
                "java.lang.Class",
                "getDeclaredMethod(Ljava/lang/String;[Ljava/lang/Class;)Ljava/lang/reflect/Method;",
                &[integer_class_object.clone(), method_name, arguments],
            )
            .await?
            .expect("method");

        let object_array = thread.class("[Ljava/lang/Object;").await?;
        let string_parameter = "42".to_object(&thread).await?;
        let reference = Reference::try_from((object_array.clone(), vec![string_parameter]))?;
        let parameters = Value::new_object(vm.garbage_collector(), reference);
        // Method.invoke ignores its receiver for static methods, even when non-null.
        for receiver in [Value::Object(None), integer_class_object.clone()] {
            let parameters = Parameters::new(vec![method.clone(), receiver, parameters.clone()]);
            let value = invoke(thread.clone(), parameters)
                .await?
                .expect("integer")
                .as_i32()?;
            assert_eq!(42, value);
        }

        // For instance methods, receiver nullness and declaring-class assignability MUST be
        // checked BEFORE argument count/type validation (JDK conformance).
        let int_class = thread.class("int").await?;
        let int_class_object = int_class.to_object(&thread).await?;
        let char_at_name = "charAt".to_object(&thread).await?;
        let char_at_param_types = Value::new_object(
            vm.garbage_collector(),
            Reference::try_from((class_array, vec![int_class_object]))?,
        );
        let char_at_method = vm
            .invoke(
                "java.lang.Class",
                "getDeclaredMethod(Ljava/lang/String;[Ljava/lang/Class;)Ljava/lang/reflect/Method;",
                &[string_class_object, char_at_name, char_at_param_types],
            )
            .await?
            .expect("charAt method");
        let empty_args = Value::new_object(
            vm.garbage_collector(),
            Reference::try_from((object_array, vec![]))?,
        );

        // Null receiver with wrong argument count must throw NullPointerException.
        let npe_err = invoke(
            thread.clone(),
            Parameters::new(vec![
                char_at_method.clone(),
                Value::Object(None),
                empty_args.clone(),
            ]),
        )
        .await
        .expect_err("null receiver must fail with NPE before arg validation");
        assert!(
            matches!(
                npe_err,
                Error::JavaError(JavaError::NullPointerException(_))
            ),
            "expected NullPointerException, got {npe_err:?}"
        );

        // Wrong receiver type with wrong argument count must report receiver mismatch, not arg count.
        let iae_err = invoke(
            thread.clone(),
            Parameters::new(vec![char_at_method, integer_class_object, empty_args]),
        )
        .await
        .expect_err("wrong receiver type must fail before arg validation");
        assert!(
            matches!(
                &iae_err,
                Error::JavaError(JavaError::IllegalArgumentException(msg))
                    if msg.contains("not an instance of declaring class")
            ),
            "expected receiver assignability IllegalArgumentException, got {iae_err:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_invoke_0() -> Result<()> {
        invoke_test(invoke_0).await
    }

    async fn get_declared_method(
        vm: &ristretto_vm::VM,
        thread: &Arc<ristretto_vm::Thread>,
        owner: &str,
        name: &str,
        param_classes: &[&str],
    ) -> Result<Value> {
        let owner_obj = thread.class(owner).await?.to_object(thread).await?;
        let name_obj = name.to_object(thread).await?;
        let class_array = thread.class("[Ljava/lang/Class;").await?;
        let mut params = Vec::with_capacity(param_classes.len());
        for param_name in param_classes {
            params.push(thread.class(param_name).await?.to_object(thread).await?);
        }
        let param_array = Value::new_object(
            vm.garbage_collector(),
            Reference::try_from((class_array, params))?,
        );
        Ok(vm
            .invoke(
                "java.lang.Class",
                "getDeclaredMethod(Ljava/lang/String;[Ljava/lang/Class;)Ljava/lang/reflect/Method;",
                &[owner_obj, name_obj, param_array],
            )
            .await?
            .expect("declared method"))
    }

    #[tokio::test]
    async fn test_invoke_0_slot_fallbacks_void_and_uninitialized_class() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;

        // 1. Slot present with matching arity but mismatched name -> slow-path fallback.
        let str_len_method =
            get_declared_method(&vm, &thread, "java/lang/String", "length", &[]).await?;
        let str_class = thread.class("java/lang/String").await?;
        let mut alt_slot = None;
        for idx in 0..str_class.methods().len() {
            if let Some(m) = str_class.method_at(idx)
                && m.parameters().is_empty()
                && m.name() != "length"
            {
                alt_slot = i32::try_from(idx).ok();
                break;
            }
        }
        let mismatched_slot = alt_slot.expect("alternative 0-arg method on String");
        str_len_method
            .as_object_mut()?
            .set_value("slot", Value::Int(mismatched_slot))?;
        let hello = "hello".to_object(&thread).await?;
        let len_res = invoke_0(
            thread.clone(),
            Parameters::new(vec![
                str_len_method.clone(),
                hello.clone(),
                Value::Object(None),
            ]),
        )
        .await?
        .expect("boxed length");
        assert_eq!(len_res.as_i32()?, 5);

        // 2. Negative slot (slot_method == None) -> descriptor lookup fallback.
        str_len_method
            .as_object_mut()?
            .set_value("slot", Value::Int(-1))?;
        let len_res2 = invoke_0(
            thread.clone(),
            Parameters::new(vec![str_len_method, hello, Value::Object(None)]),
        )
        .await?
        .expect("boxed length via descriptor");
        assert_eq!(len_res2.as_i32()?, 5);
        Ok(())
    }

    #[tokio::test]
    async fn test_invoke_0_void_and_uninitialized_class() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let obj_array_cls = thread.class("[Ljava/lang/Object;").await?;

        // Void return method -> returns Some(Value::Object(None)).
        let sb = thread.object("java/lang/StringBuilder", "", &[]).await?;
        let set_len = get_declared_method(
            &vm,
            &thread,
            "java/lang/StringBuilder",
            "setLength",
            &["int"],
        )
        .await?;
        let boxed_zero = thread
            .try_invoke(
                "java.lang.Integer",
                "valueOf(I)Ljava/lang/Integer;",
                &[Value::Int(0)],
            )
            .await?;
        let args = Value::new_object(gc, Reference::try_from((obj_array_cls, vec![boxed_zero]))?);
        let void_res = invoke_0(thread.clone(), Parameters::new(vec![set_len, sb, args])).await?;
        assert_eq!(void_res, Some(Value::Object(None)));

        // Uninitialized declaring class triggers `class::get_class` initialization path.
        let uninit_class = thread
            .load_and_link_class(&ristretto_classfile::JavaStr::cow_from_str(
                "java/util/Currency",
            ))
            .await?;
        if !uninit_class.is_initialized()? {
            let class_arr = thread.class("[Ljava/lang/Class;").await?;
            let empty_params = Value::new_object(gc, Reference::try_from((class_arr, vec![]))?);
            let m = vm
                .invoke(
                    "java.lang.Class",
                    "getDeclaredMethod(Ljava/lang/String;[Ljava/lang/Class;)Ljava/lang/reflect/Method;",
                    &[
                        uninit_class.to_object(&thread).await?,
                        "getAvailableCurrencies".to_object(&thread).await?,
                        empty_params,
                    ],
                )
                .await?
                .expect("getAvailableCurrencies");
            let res = invoke_0(
                thread.clone(),
                Parameters::new(vec![m, Value::Object(None), Value::Object(None)]),
            )
            .await?;
            assert!(res.is_some());
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_box_return_value_all_types() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let bool_val = box_return_value(thread.as_ref(), "boolean", Value::Int(1)).await?;
        assert_eq!(bool_val.as_object_ref()?.value("value")?.as_i32()?, 1);
        let byte_val = box_return_value(thread.as_ref(), "byte", Value::Int(7)).await?;
        assert_eq!(byte_val.as_object_ref()?.value("value")?.as_i32()?, 7);
        let char_val = box_return_value(thread.as_ref(), "char", Value::Int(65)).await?;
        assert_eq!(char_val.as_object_ref()?.value("value")?.as_i32()?, 65);
        let short_val = box_return_value(thread.as_ref(), "short", Value::Int(12)).await?;
        assert_eq!(short_val.as_object_ref()?.value("value")?.as_i32()?, 12);
        let int_val = box_return_value(thread.as_ref(), "int", Value::Int(42)).await?;
        assert_eq!(int_val.as_object_ref()?.value("value")?.as_i32()?, 42);
        let long_val = box_return_value(thread.as_ref(), "long", Value::Long(99)).await?;
        assert_eq!(long_val.as_object_ref()?.value("value")?.as_i64()?, 99);
        let float_val = box_return_value(thread.as_ref(), "float", Value::Float(1.5)).await?;
        assert_eq!(
            float_val
                .as_object_ref()?
                .value("value")?
                .as_f32()?
                .to_bits(),
            1.5f32.to_bits()
        );
        let double_val = box_return_value(thread.as_ref(), "double", Value::Double(2.5)).await?;
        assert_eq!(
            double_val
                .as_object_ref()?
                .value("value")?
                .as_f64()?
                .to_bits(),
            2.5f64.to_bits()
        );
        let str_val = "plain".to_object(&thread).await?;
        let ref_val = box_return_value(thread.as_ref(), "java/lang/String", str_val).await?;
        assert_eq!(ref_val.as_string()?, "plain");
        Ok(())
    }

    #[tokio::test]
    async fn test_execute_and_wrap_exceptions() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let obj_array_cls = thread.class("[Ljava/lang/Object;").await?;

        // 1. Java Throwable thrown by invoked method -> wrapped in InvocationTargetException.
        let parse_int = get_declared_method(
            &vm,
            &thread,
            "java/lang/Integer",
            "parseInt",
            &["java/lang/String"],
        )
        .await?;
        let bad_arg = "not_an_int".to_object(&thread).await?;
        let args = Value::new_object(gc, Reference::try_from((obj_array_cls, vec![bad_arg]))?);
        let err = invoke_0(
            thread.clone(),
            Parameters::new(vec![parse_int, Value::Object(None), args]),
        )
        .await
        .expect_err("parseInt should throw");
        let Error::Throwable(wrapper) = err else {
            return Err(Error::InternalError(format!(
                "expected Throwable, got {err:?}"
            )));
        };
        assert_eq!(
            wrapper.as_object_ref()?.class().name(),
            "java/lang/reflect/InvocationTargetException"
        );

        // 2. JavaError with non-empty message (System.arraycopy with null src).
        let sys_class = thread.class("java/lang/System").await?;
        let arraycopy =
            sys_class.try_get_method("arraycopy", "(Ljava/lang/Object;ILjava/lang/Object;II)V")?;
        let resolved_ac = ResolvedMethod {
            declaring_class: sys_class,
            method: arraycopy,
        };
        let err_msg = execute_and_wrap(
            thread.as_ref(),
            &resolved_ac,
            &[
                Value::Object(None),
                Value::Int(0),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
            ],
        )
        .await
        .expect_err("arraycopy with null should wrap JavaError");
        assert!(matches!(err_msg, Error::Throwable(_)));

        // 3. JavaError with empty message (Object.notify without holding monitor).
        let obj_class = thread.class("java/lang/Object").await?;
        let notify = obj_class.try_get_method("notify", "()V")?;
        let resolved_notify = ResolvedMethod {
            declaring_class: obj_class,
            method: notify,
        };
        let target_obj = thread.object("java/lang/Object", "", &[]).await?;
        let err_empty = execute_and_wrap(thread.as_ref(), &resolved_notify, &[target_obj])
            .await
            .expect_err("notify without monitor should wrap JavaError");
        assert!(matches!(err_empty, Error::Throwable(_)));

        // 4. Non-JavaError (missing argument / internal error) passes through.
        let passthrough = execute_and_wrap(thread.as_ref(), &resolved_notify, &[]).await;
        assert!(passthrough.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn test_invoke_polymorphic_placeholder_paths() -> Result<()> {
        let (vm, thread) = crate::test::java21_thread().await?;
        let gc = vm.garbage_collector();
        let obj_array_cls = thread.class("[Ljava/lang/Object;").await?;

        // Wrong number of arguments.
        let wrong_cnt = invoke_polymorphic_placeholder(
            thread.as_ref(),
            "java/lang/invoke/MethodHandle",
            "invoke",
            "java/lang/Object",
            &[],
        )
        .await
        .expect_err("wrong count");
        assert!(matches!(
            wrong_cnt,
            Error::JavaError(JavaError::IllegalArgumentException(_))
        ));

        // Non-array non-null argument.
        let str_val = "bad".to_object(&thread).await?;
        let bad_type = invoke_polymorphic_placeholder(
            thread.as_ref(),
            "java/lang/invoke/MethodHandle",
            "invoke",
            "java/lang/Object",
            &[str_val],
        )
        .await
        .expect_err("non-array arg");
        assert!(matches!(
            bad_type,
            Error::JavaError(JavaError::IllegalArgumentException(_))
        ));

        // MethodHandle via invoke_0 (hits lines 138-145 and MethodHandle branch).
        let obj_cls_obj = thread
            .class("java/lang/Object")
            .await?
            .to_object(&thread)
            .await?;
        let mh = vm
            .invoke(
                "java.lang.invoke.MethodHandles",
                "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[obj_cls_obj],
            )
            .await?
            .expect("identity MethodHandle");
        let mh_invoke = get_declared_method(
            &vm,
            &thread,
            "java/lang/invoke/MethodHandle",
            "invoke",
            &["[Ljava/lang/Object;"],
        )
        .await?;
        let inner_arr =
            Value::new_object(gc, Reference::try_from((obj_array_cls.clone(), vec![]))?);
        let outer_args =
            Value::new_object(gc, Reference::try_from((obj_array_cls, vec![inner_arr]))?);
        let mh_err = invoke_0(
            thread.clone(),
            Parameters::new(vec![mh_invoke, mh, outer_args]),
        )
        .await
        .expect_err("MethodHandle.invoke reflectively fails");
        assert!(matches!(mh_err, Error::Throwable(_)));

        // VarHandle on Java 21 (< JAVA_24 -> UnsatisfiedLinkError wrapped in ITE).
        let vh_err_21 = invoke_polymorphic_placeholder(
            thread.as_ref(),
            "java/lang/invoke/VarHandle",
            "get",
            "java/lang/Object",
            &[Value::Object(None)],
        )
        .await
        .expect_err("VarHandle on Java 21");
        assert!(matches!(vh_err_21, Error::Throwable(_)));
        Ok(())
    }

    #[tokio::test]
    async fn test_invoke_polymorphic_placeholder_varhandle_java25() -> Result<()> {
        let (_vm25, thread25) = crate::test::java25_thread().await?;
        let vh_err_25 = invoke_polymorphic_placeholder(
            thread25.as_ref(),
            "java/lang/invoke/VarHandle",
            "get",
            "java/lang/Object",
            &[Value::Object(None)],
        )
        .await
        .expect_err("VarHandle on Java 25");
        assert!(matches!(vh_err_25, Error::Throwable(_)));
        Ok(())
    }
}
