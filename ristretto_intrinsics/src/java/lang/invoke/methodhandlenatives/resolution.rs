use super::access::{
    check_field_access, check_method_access, check_type_aliases, constrain_descriptor_types,
};
use super::member::member_field_type;
use super::{LookupModeFlags, MemberNameFlags};
use crate::bounds;
use crate::java::lang::class::{get_class_name, get_class_no_init};
use ristretto_classfile::VersionSpecification::{Equal, GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{
    FieldAccessFlags, FieldType, JAVA_8, JAVA_11, JAVA_17, JavaStr, MethodAccessFlags,
    ReferenceKind,
};
use ristretto_classloader::{
    Class, Method, MethodResolutionError, Object, POLYMORPHIC_METHODS, ResolvedMethod, Value,
};
use ristretto_macros::{async_method, intrinsic_method};
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::{
    IllegalAccessError, IncompatibleClassChangeError, NoSuchFieldError, NoSuchMethodError,
};
use ristretto_types::{Error, JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

/// Per-VM cached immutable boxed `java/lang/Long(0)` reused for method `MemberName.vmindex`
/// slots so `MethodHandleNatives.resolve` does not allocate a new `Long` object on every call.
struct CachedZeroLong(Value);

/// Allocates a boxed `java/lang/Long` directly in Rust without executing a Java `Long.<init>` frame.
async fn box_long_fast<T: Thread + 'static>(thread: &T, value: i64) -> Result<Value> {
    let vm = thread.vm()?;
    if value == 0
        && let Some(cached) = vm.resource_manager().get::<CachedZeroLong>()
    {
        return Ok(cached.0.clone());
    }
    let gc = vm.garbage_collector();
    let long_class = thread.class("java/lang/Long").await?;
    let mut obj = Object::new_in_async(gc, long_class).await?;
    obj.set_value("value", Value::Long(value))?;
    let boxed = Value::try_from_object_async(gc, obj).await?;
    if value == 0 {
        let _ = vm.resource_manager().insert(CachedZeroLong(boxed.clone()));
    }
    Ok(boxed)
}

/// Resolves synthetic methods for `...$Holder` classes.
#[expect(clippy::needless_pass_by_value)]
fn resolve_holder_methods(
    class: Arc<Class>,
    method_name: &str,
    method_descriptor: &str,
) -> Result<Arc<Method>> {
    // For holder classes, the methods may not exist in the class file.
    // They are provided by intrinsics and we need to create synthetic methods.
    let class_name = class.name();

    // Check if the class is a holder class
    let is_holder = matches!(
        class_name,
        "java/lang/invoke/DirectMethodHandle$Holder"
            | "java/lang/invoke/DelegatingMethodHandle$Holder"
            | "java/lang/invoke/Invokers$Holder"
            | "java/lang/invoke/LambdaForm$Holder"
            | "java/lang/invoke/VarHandleGuards"
    ) || class_name.starts_with("java/lang/invoke/LambdaForm$");

    // First try to get the method from the class
    if let Ok(method) = class.try_get_method(method_name, method_descriptor) {
        return Ok(method);
    }

    // Try with the polymorphic signature
    let polymorphic_descriptor = "([Ljava/lang/Object;)Ljava/lang/Object;";
    if let Ok(method) = class.try_get_method(method_name, polymorphic_descriptor) {
        return Ok(method);
    }

    // For holder classes, create a synthetic method for intrinsics
    if is_holder {
        use ristretto_classfile::{FieldType, JavaStr, MethodAccessFlags};

        let definition = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC
                | MethodAccessFlags::STATIC
                | MethodAccessFlags::NATIVE,
            name_index: 0,
            descriptor_index: 0,
            attributes: Vec::new(),
        };

        let descriptor_to_use = JavaStr::cow_from_str(polymorphic_descriptor);
        let (parameters, return_type) = FieldType::parse_method_descriptor(&descriptor_to_use)?;

        let method = Method::new_synthetic(
            definition,
            method_name.to_string(),
            descriptor_to_use.to_string(),
            parameters,
            return_type,
        );

        return Ok(Arc::new(method));
    }

    // If not a holder class, return the original error
    Ok(class.try_get_method(method_name, method_descriptor)?)
}

/// Searches for a lambda method in interface classes.
///
/// Lambda methods in interface default methods (like `Function.andThen`) are private instance
/// methods on the interface itself. When the `MemberName.clazz` is incorrectly set to `Object`,
/// we need to find the actual interface that defines the lambda method.
///
/// We use the method's parameter types to identify candidate interfaces, since lambda methods
/// often have the interface type as their first parameter (for captured `this`).
async fn find_lambda_method_in_interfaces<T: Thread + 'static>(
    thread: &T,
    parameter_descriptors: &[String],
    method_name: &str,
    method_descriptor: &str,
) -> Result<Option<(Arc<Class>, Arc<Method>)>> {
    // Extract interface class names from parameter descriptors
    // Lambda methods typically capture 'this' as the first parameter
    for param_desc in parameter_descriptors {
        // Check if this is an object type descriptor (L...;) and load the class
        if let Some(class_name) = param_desc
            .strip_prefix('L')
            .and_then(|s| s.strip_suffix(';'))
            && let Ok(candidate_class) = thread.class(class_name).await
        {
            // Check if this class has the lambda method
            if let Ok(method) = candidate_class.try_get_method(method_name, method_descriptor) {
                return Ok(Some((candidate_class, method)));
            }

            // Also check interfaces of the class
            if let Ok(interfaces) = candidate_class.interfaces() {
                for interface in interfaces {
                    if let Ok(method) = interface.try_get_method(method_name, method_descriptor) {
                        return Ok(Some((interface, method)));
                    }
                }
            }
        }
    }

    // Also try common functional interfaces based on the method name pattern
    // e.g., lambda$andThen$0 is likely from Function, IntUnaryOperator, etc.
    let potential_interfaces = get_potential_interfaces_from_method_name(method_name);
    for interface_name in potential_interfaces {
        if let Ok(interface_class) = thread.class(interface_name).await
            && let Ok(method) = interface_class.try_get_method(method_name, method_descriptor)
        {
            return Ok(Some((interface_class, method)));
        }
    }

    Ok(None)
}

/// Returns potential interface class names based on a lambda method name.
///
/// Lambda methods follow the pattern `lambda$<method>$<number>`, where `<method>` is the
/// name of the method that created the lambda. We can use this to guess the interface.
fn get_potential_interfaces_from_method_name(method_name: &str) -> Vec<&'static str> {
    // Extract the method name from the lambda pattern: lambda$methodName$number
    let parts: Vec<&str> = method_name.split('$').collect();
    if parts.len() < 2 {
        return Vec::new();
    }

    let Some(&origin_method) = parts.get(1) else {
        return Vec::new();
    };

    // Map common method names to their likely interfaces
    match origin_method {
        "andThen" => vec![
            "java/util/function/Function",
            "java/util/function/BiFunction",
            "java/util/function/Consumer",
            "java/util/function/BiConsumer",
            "java/util/function/IntUnaryOperator",
            "java/util/function/LongUnaryOperator",
            "java/util/function/DoubleUnaryOperator",
            "java/util/function/IntConsumer",
            "java/util/function/LongConsumer",
            "java/util/function/DoubleConsumer",
        ],
        "compose" => vec![
            "java/util/function/Function",
            "java/util/function/IntUnaryOperator",
            "java/util/function/LongUnaryOperator",
            "java/util/function/DoubleUnaryOperator",
        ],
        "negate" => vec![
            "java/util/function/Predicate",
            "java/util/function/IntPredicate",
            "java/util/function/LongPredicate",
            "java/util/function/DoublePredicate",
        ],
        "and" | "or" => vec![
            "java/util/function/Predicate",
            "java/util/function/IntPredicate",
            "java/util/function/LongPredicate",
            "java/util/function/DoublePredicate",
            "java/util/function/BiPredicate",
        ],
        "identity" => vec![
            "java/util/function/Function",
            "java/util/function/UnaryOperator",
            "java/util/function/IntUnaryOperator",
            "java/util/function/LongUnaryOperator",
            "java/util/function/DoubleUnaryOperator",
        ],
        _ => Vec::new(),
    }
}

/// Searches for an interface method based on parameter types.
///
/// This is used when a method on Object cannot be found, but might be an interface method
/// like `Collection.stream()`. We search interfaces that could define the method.
async fn find_interface_method_from_params<T: Thread + 'static>(
    thread: &T,
    parameter_descriptors: &[String],
    method_name: &str,
    method_descriptor: &str,
) -> Result<Option<(Arc<Class>, Arc<Method>)>> {
    // Search interfaces based on parameter types
    for param_desc in parameter_descriptors {
        if let Some(class_name) = param_desc
            .strip_prefix('L')
            .and_then(|s| s.strip_suffix(';'))
            && let Ok(candidate_class) = thread.class(class_name).await
        {
            // Check if this class or its interfaces have the method
            if let Ok(method) = candidate_class.try_get_method(method_name, method_descriptor) {
                return Ok(Some((candidate_class, method)));
            }

            // Check interfaces of the class
            if let Ok(interfaces) = candidate_class.interfaces() {
                for interface in interfaces {
                    if let Ok(method) = interface.try_get_method(method_name, method_descriptor) {
                        return Ok(Some((interface, method)));
                    }
                    // Also check super-interfaces
                    if let Some(result) = search_interface_hierarchy_for_method(
                        &interface,
                        method_name,
                        method_descriptor,
                    )
                    .await?
                    {
                        return Ok(Some(result));
                    }
                }
            }
        }
    }

    // Try common interfaces based on method name
    let common_interfaces = get_common_interfaces_for_method(method_name);
    for interface_name in common_interfaces {
        if let Ok(interface_class) = thread.class(interface_name).await
            && let Ok(method) = interface_class.try_get_method(method_name, method_descriptor)
        {
            return Ok(Some((interface_class, method)));
        }
    }

    Ok(None)
}

/// Recursively search interface hierarchy for a method.
#[async_method]
async fn search_interface_hierarchy_for_method(
    interface: &Arc<Class>,
    method_name: &str,
    method_descriptor: &str,
) -> Result<Option<(Arc<Class>, Arc<Method>)>> {
    if let Ok(method) = interface.try_get_method(method_name, method_descriptor) {
        return Ok(Some((interface.clone(), method)));
    }

    if let Ok(super_interfaces) = interface.interfaces() {
        for super_interface in super_interfaces {
            if let Some(result) = search_interface_hierarchy_for_method(
                &super_interface,
                method_name,
                method_descriptor,
            )
            .await?
            {
                return Ok(Some(result));
            }
        }
    }

    Ok(None)
}

/// Returns common interface names for a given method name.
fn get_common_interfaces_for_method(method_name: &str) -> Vec<&'static str> {
    match method_name {
        "stream" | "parallelStream" => {
            vec!["java/util/Collection", "java/util/List", "java/util/Set"]
        }
        "iterator" | "forEach" | "spliterator" => {
            vec!["java/lang/Iterable", "java/util/Collection"]
        }
        "getTypeName" => vec!["java/lang/Class", "java/lang/reflect/Type"],
        _ => Vec::new(),
    }
}

/// Search all loaded interfaces for a method.
/// This is a fallback for when parameter-based search fails,
/// used for default interface methods with no parameters.
async fn search_all_loaded_interfaces<T: Thread + 'static>(
    thread: &T,
    method_name: &str,
    method_descriptor: &str,
) -> Result<Option<(Arc<Class>, Arc<Method>)>> {
    let vm = thread.vm()?;
    let class_loader_lock = vm.class_loader();
    let class_loader = class_loader_lock.read().await;

    // Get all loaded classes and search for interfaces with the method
    for class in class_loader.loaded_classes().await {
        if class.is_interface()
            && let Ok(method) = class.try_get_method(method_name, method_descriptor)
        {
            // Check if it's a default method (not abstract)
            if !method.access_flags().contains(MethodAccessFlags::ABSTRACT) {
                return Ok(Some((class.clone(), method)));
            }
        }
    }

    Ok(None)
}

/// Returns null for a speculative miss and propagates the error otherwise.
///
/// Resolution is treated as a probe, so callers expect a null `MemberName` instead of an exception.
pub(super) fn resolution_failure(speculative_resolve: bool, error: Error) -> Result<Option<Value>> {
    if speculative_resolve {
        Ok(None)
    } else {
        Err(error)
    }
}

/// Resolves a member name to a method, field, or constructor.
///
/// # Errors
/// Returns an error if the member cannot be resolved.
pub async fn resolve<T: Thread + 'static>(
    thread: Arc<T>,
    member_self: Value,
    caller: Option<Arc<Class>>,
    lookup_mode_flags: &LookupModeFlags,
    speculative_resolve: bool,
) -> Result<Option<Value>> {
    let (class_object, name, flags) = {
        let member_self = member_self.as_object_ref()?;
        let class_object = member_self.value("clazz")?;
        let name = member_self.value("name")?;
        let flags = member_self.value("flags")?.as_i32()?;
        (class_object, name, flags)
    };
    // Per JVM spec §5.4.3, member resolution should only load and link the class,
    // NOT initialize it. Class initialization (§5.5) only occurs on active use
    // (e.g., new, getstatic, invokestatic), not during resolution.
    let class = get_class_no_init(&*thread, &class_object).await?;
    let member_name_flags = MemberNameFlags::from_bits_truncate(flags);

    if member_name_flags.contains(MemberNameFlags::IS_METHOD)
        || member_name_flags.contains(MemberNameFlags::IS_CONSTRUCTOR)
    {
        resolve_method(
            &thread,
            member_self,
            caller.as_ref(),
            *lookup_mode_flags,
            speculative_resolve,
            &name,
            flags,
            &class,
        )
        .await
    } else if member_name_flags.contains(MemberNameFlags::IS_FIELD) {
        resolve_field(
            &thread,
            member_self,
            caller,
            *lookup_mode_flags,
            speculative_resolve,
            &name,
            flags,
            &class,
        )
        .await
    } else {
        Err(InternalError(format!(
            "Unsupported member name flag: {member_name_flags:?}"
        )))
    }
}

/// Resolves a method in the given class, checking access permissions and returning the member self
/// if successful.
#[expect(clippy::too_many_arguments)]
#[expect(clippy::too_many_lines)]
async fn resolve_method<T: Thread + 'static>(
    thread: &T,
    member_self: Value,
    caller: Option<&Arc<Class>>,
    lookup_mode_flags: LookupModeFlags,
    speculative_resolve: bool,
    name: &Value,
    flags: i32,
    class: &Arc<Class>,
) -> Result<Option<Value>> {
    let reference_kind = get_reference_kind(flags)?;
    let method_type = {
        let member_self = member_self.as_object_ref()?;
        member_self.value("type")?
    };

    let (parameter_descriptors, return_descriptor, type_mirrors, prebuilt_descriptor) = {
        let class_name = {
            let method_type_ref = method_type.as_object_ref()?;
            method_type_ref.class().name().to_string()
        };

        if class_name == "java/lang/invoke/MethodType" {
            let method_type_ref = method_type.as_object_ref()?;
            if lookup_mode_flags.contains(LookupModeFlags::TRUSTED)
                && class.name() != "java/lang/Object"
                && let Ok(cached_desc) = method_type_ref.value("methodDescriptor")
                && !cached_desc.is_null()
                && let Ok(desc_str) = cached_desc.as_string()
            {
                (Vec::new(), String::new(), Vec::new(), Some(desc_str))
            } else {
                let parameter_types = method_type_ref.value("ptypes")?;
                let parameters: Vec<Value> = parameter_types.try_into()?;
                let mut parameter_descriptors = Vec::with_capacity(parameters.len());
                let mut mirrors = Vec::with_capacity(parameters.len() + 1);
                for parameter in parameters {
                    let class_object = parameter.as_object_ref()?;
                    let class_name = get_class_name(&class_object)?;
                    let descriptor = Class::convert_to_descriptor(&class_name);
                    drop(class_object);
                    parameter_descriptors.push(descriptor);
                    mirrors.push(parameter);
                }
                let return_type = method_type_ref.value("rtype")?;
                let return_class_name = get_class_name(&*return_type.as_object_ref()?)?;
                let return_descriptor = Class::convert_to_descriptor(&return_class_name);
                mirrors.push(return_type);
                (parameter_descriptors, return_descriptor, mirrors, None)
            }
        } else if class_name.starts_with('[') {
            let method_type_ref = method_type.as_reference()?;
            let (_class, elements) = method_type_ref.as_class_vec_ref()?;
            if elements.is_empty() {
                return Err(InternalError("Invalid type array".to_string()));
            }
            // elements[0] is return type (Class)
            // elements[1..] are parameter types (Class)
            let return_type = bounds::index(&elements, 0, "MethodHandleNatives return type")?;
            let return_type_obj = return_type.as_object_ref()?;
            let return_class_name = get_class_name(&return_type_obj)?;
            let return_descriptor = Class::convert_to_descriptor(&return_class_name);

            let mut parameter_descriptors = Vec::with_capacity(elements.len() - 1);
            let mut mirrors = Vec::with_capacity(elements.len());
            for parameter in elements.iter().skip(1) {
                let class_object = parameter.as_object_ref()?;
                let class_name = get_class_name(&class_object)?;
                let descriptor = Class::convert_to_descriptor(&class_name);
                parameter_descriptors.push(descriptor);
                mirrors.push(parameter.clone());
            }
            mirrors.push(return_type.clone());
            (parameter_descriptors, return_descriptor, mirrors, None)
        } else if class_name == "java/lang/String" {
            let descriptor = method_type.as_string()?;
            if class.name() == "java/lang/Object" {
                let descriptor_js = JavaStr::cow_from_str(&descriptor);
                let (params, ret) = FieldType::parse_method_descriptor(&descriptor_js)?;
                let parameter_descriptors: Vec<String> =
                    params.iter().map(FieldType::descriptor).collect();
                let return_descriptor = ret.map_or_else(|| "V".to_string(), |r| r.descriptor());
                (
                    parameter_descriptors,
                    return_descriptor,
                    Vec::new(),
                    Some(descriptor),
                )
            } else {
                (Vec::new(), String::new(), Vec::new(), Some(descriptor))
            }
        } else {
            return Err(InternalError(["Unsupported type: ", &class_name].concat()));
        }
    };

    let method_name = name.as_string()?;
    let method_descriptor = if let Some(desc) = prebuilt_descriptor {
        desc
    } else {
        let mut method_descriptor = String::with_capacity(
            parameter_descriptors.iter().map(String::len).sum::<usize>()
                + return_descriptor.len()
                + 2,
        );
        method_descriptor.push('(');
        for descriptor in &parameter_descriptors {
            method_descriptor.push_str(descriptor);
        }
        method_descriptor.push(')');
        method_descriptor.push_str(&return_descriptor);
        method_descriptor
    };
    let (resolved_class, method, is_lambda_method) = match class.name() {
        "java/lang/invoke/MethodHandle" | "java/lang/invoke/VarHandle" => {
            let holder = class.clone();
            let method = resolve_holder_methods(holder, &method_name, &method_descriptor);
            let method = match method {
                Ok(method) => method,
                Err(error) => return resolution_failure(speculative_resolve, error),
            };
            (class.clone(), method, false)
        }
        _ => {
            match class.resolve_method(&method_name, &method_descriptor) {
                Ok(target) => (target.declaring_class, target.method, false),
                Err(error)
                    if method_name.starts_with("lambda$") && class.name() == "java/lang/Object" =>
                {
                    // For lambda methods on Object, the MemberName.clazz was incorrectly set.
                    // Search for the method in interfaces based on the method signature.
                    // Lambda methods in interface default methods typically have the interface
                    // type as their first parameter.
                    if let Some((found_class, found_method)) = find_lambda_method_in_interfaces(
                        thread,
                        &parameter_descriptors,
                        &method_name,
                        &method_descriptor,
                    )
                    .await?
                    {
                        // Update the MemberName's clazz field to the correct class
                        let class_object = found_class.to_object(thread).await?;
                        {
                            let mut member_self_mut = member_self.as_object_mut()?;
                            member_self_mut.set_value("clazz", class_object)?;
                        }
                        // Lambda methods are private but invoked through method handles
                        // which already have appropriate access, so skip access check
                        (found_class, found_method, true)
                    } else {
                        return resolution_failure(speculative_resolve, error.into());
                    }
                }
                Err(error) if class.name() == "java/lang/Object" => {
                    // For non-lambda methods on Object (like interface methods),
                    // search for the method in interfaces based on parameter types.
                    // This handles cases like Collection.stream() invoked via method handles.
                    if let Some((found_class, found_method)) = find_interface_method_from_params(
                        thread,
                        &parameter_descriptors,
                        &method_name,
                        &method_descriptor,
                    )
                    .await?
                    {
                        // Update the MemberName's clazz field to the correct class
                        let class_object = found_class.to_object(thread).await?;
                        {
                            let mut member_self_mut = member_self.as_object_mut()?;
                            member_self_mut.set_value("clazz", class_object)?;
                        }
                        (found_class, found_method, false)
                    } else if let Some((found_class, found_method)) =
                        search_all_loaded_interfaces(thread, &method_name, &method_descriptor)
                            .await?
                    {
                        // Fallback: search all loaded interfaces for the method
                        // This handles default methods with no parameters
                        let class_object = found_class.to_object(thread).await?;
                        {
                            let mut member_self_mut = member_self.as_object_mut()?;
                            member_self_mut.set_value("clazz", class_object)?;
                        }
                        (found_class, found_method, false)
                    } else {
                        return resolution_failure(speculative_resolve, error.into());
                    }
                }
                Err(_) => {
                    let missing = [class.name(), ".", &method_name, &method_descriptor].concat();
                    let error = NoSuchMethodError(missing);
                    return resolution_failure(speculative_resolve, error.into());
                }
            }
        }
    };

    // Access control enforcement (skip for lambda methods)
    let method_access_flags = method.access_flags();
    if !is_lambda_method
        && !check_method_access(
            thread,
            caller,
            &resolved_class,
            *method_access_flags,
            lookup_mode_flags,
        )
        .await?
    {
        return if speculative_resolve {
            // If speculative, return None (fail silently)
            Ok(None)
        } else {
            Err(IllegalAccessError(
                [
                    "member is ",
                    if method_access_flags.contains(MethodAccessFlags::PRIVATE) {
                        "private"
                    } else {
                        "inaccessible"
                    },
                    ": ",
                    resolved_class.name(),
                    ".",
                    &method_name,
                    &method_descriptor,
                ]
                .concat(),
            )
            .into())
        };
    }

    // VarForm probes static access-mode implementations. An inherited signature-polymorphic
    // VarHandle instance method cannot satisfy that lookup.
    if reference_kind == ReferenceKind::InvokeStatic && !method.is_static() {
        let error = IncompatibleClassChangeError(format!(
            "Expected static method {}.{method_name}{method_descriptor}",
            class.name()
        ));
        return resolution_failure(speculative_resolve, error.into());
    }

    let is_polymorphic = POLYMORPHIC_METHODS
        .get(&(resolved_class.name(), method.name()))
        .is_some();
    if !is_lambda_method
        && !is_polymorphic
        && !lookup_mode_flags.contains(LookupModeFlags::TRUSTED)
        && let Err(error) =
            check_type_aliases(thread, &resolved_class, &type_mirrors, "method").await
    {
        return resolution_failure(speculative_resolve, error);
    }

    if let Err(error) = constrain_descriptor_types(
        caller,
        &resolved_class,
        lookup_mode_flags,
        method.parameters().iter().chain(method.return_type()),
    ) {
        return resolution_failure(speculative_resolve, error);
    }

    let modifiers = i32::from(method_access_flags.bits());
    let flags = flags | modifiers;
    // These handles defer conflicting defaults to invocation. Keep the symbolic
    // target instead of exposing an arbitrary default as the declaring class.
    // Virtual calls can still succeed when the receiver provides an override.
    let needs_conflict_target = match reference_kind {
        ReferenceKind::InvokeSpecial => true,
        ReferenceKind::InvokeVirtual => !class.is_interface(),
        _ => false,
    };
    let deferred_conflict = needs_conflict_target
        && matches!(
            class.select_special_method(
                class,
                &ResolvedMethod {
                    declaring_class: resolved_class.clone(),
                    method: method.clone(),
                },
            ),
            Err(MethodResolutionError::IncompatibleClassChange(_))
        );
    let declaring_class = if deferred_conflict || Arc::ptr_eq(&resolved_class, class) {
        None
    } else {
        Some(resolved_class.to_object(thread).await?)
    };
    {
        // vmindex is used by OpenJDK MethodHandle implementation.
        // For methods, it's typically a vtable index or similar.
        // Since we intercept execution, we can use 0 or a placeholder.
        // Must be a boxed Long object to match the field type Ljava/lang/Object;
        let vmindex = box_long_fast(thread, 0).await?;
        let mut member_self = member_self.as_object_mut()?;
        member_self.set_value("flags", Value::from(flags))?;
        if let Some(declaring_class) = declaring_class {
            member_self.set_value("clazz", declaring_class)?;
        }
        member_self.set_value("vmindex", vmindex)?;
    }
    Ok(Some(member_self))
}

/// Resolves a field in the given class, checking access permissions and returning the member self
/// if successful.
#[expect(clippy::too_many_arguments)]
async fn resolve_field<T: Thread + 'static>(
    thread: &T,
    member_self: Value,
    caller: Option<Arc<Class>>,
    lookup_mode_flags: LookupModeFlags,
    speculative_resolve: bool,
    name: &Value,
    flags: i32,
    class: &Arc<Class>,
) -> Result<Option<Value>> {
    let reference_kind = get_reference_kind(flags)?;
    let field_name = name.as_string()?;
    let mirror = member_self.as_object_ref()?.value("type")?;
    let field_type = member_field_type(&mirror)?;
    let Some((declaring, field)) = class.resolve_field(&field_name, field_type.as_ref())? else {
        let missing = [class.name(), ".", &field_name].concat();
        return resolution_failure(speculative_resolve, NoSuchFieldError(missing).into());
    };
    let field_access_flags = field.access_flags();
    if !check_field_access(
        thread,
        caller.clone(),
        &declaring,
        *field_access_flags,
        lookup_mode_flags,
    )
    .await?
    {
        return if speculative_resolve {
            Ok(None)
        } else {
            Err(IllegalAccessError(
                [
                    "member is ",
                    if field_access_flags.contains(FieldAccessFlags::PRIVATE) {
                        "private"
                    } else {
                        "inaccessible"
                    },
                    ": ",
                    declaring.name(),
                    ".",
                    &field_name,
                ]
                .concat(),
            )
            .into())
        };
    }
    if !lookup_mode_flags.contains(LookupModeFlags::TRUSTED)
        && !mirror.is_null()
        && mirror
            .as_object_ref()
            .is_ok_and(|obj| obj.class().name() == "java/lang/Class")
        && let Err(error) =
            check_type_aliases(thread, &declaring, std::slice::from_ref(&mirror), "field").await
    {
        return resolution_failure(speculative_resolve, error);
    }
    if let Err(error) = constrain_descriptor_types(
        caller.as_ref(),
        &declaring,
        lookup_mode_flags,
        std::iter::once(field.field_type()),
    ) {
        return resolution_failure(speculative_resolve, error);
    }
    // Lookup.checkField checks the requested kind against the resolved modifiers. The JDK
    // also uses getField to discover static fields when constructing a direct handle.
    let is_static = field_access_flags.contains(FieldAccessFlags::STATIC);
    let kind = match reference_kind {
        ReferenceKind::GetField | ReferenceKind::GetStatic if is_static => ReferenceKind::GetStatic,
        ReferenceKind::GetField | ReferenceKind::GetStatic => ReferenceKind::GetField,
        ReferenceKind::PutField | ReferenceKind::PutStatic if is_static => ReferenceKind::PutStatic,
        ReferenceKind::PutField | ReferenceKind::PutStatic => ReferenceKind::PutField,
        kind => kind,
    };
    let shift = MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
    let flags = (flags & !(MemberNameFlags::REFERENCE_KIND_MASK.bits() << shift))
        | (i32::from(kind.kind()) << shift)
        | i32::from(field_access_flags.bits());
    {
        let field_offset = if is_static {
            declaring.field_storage_slot(&field)?
        } else {
            declaring.field_byte_offset_for(&field)?
        };
        let vmindex = box_long_fast(thread, i64::try_from(field_offset)?).await?;
        let mirror = if Arc::ptr_eq(&declaring, class) {
            None
        } else {
            Some(declaring.to_object(thread).await?)
        };
        let mut member_self = member_self.as_object_mut()?;
        if let Some(mirror) = mirror {
            member_self.set_value("clazz", mirror)?;
        }
        member_self.set_value("flags", Value::from(flags))?;
        member_self.set_value("vmindex", vmindex)?;
    }
    Ok(Some(member_self))
}

/// Extracts the reference kind from the flags of a member name.
#[expect(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
pub(super) fn get_reference_kind(flags: i32) -> Result<ReferenceKind> {
    let flags = flags as u32;
    let shift = MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
    let mask = MemberNameFlags::REFERENCE_KIND_MASK.bits() as u32;
    let reference_kind = ((flags >> shift) & mask) as u8;
    ReferenceKind::try_from(reference_kind).map_err(Into::into)
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandleNatives.resolve(Ljava/lang/invoke/MemberName;Ljava/lang/Class;)Ljava/lang/invoke/MemberName;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn resolve_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let caller = parameters.pop()?;
    let caller = if caller.is_null() {
        None
    } else {
        Some(get_class_no_init(&*thread, &caller).await?)
    };
    let member_self = parameters.pop()?;
    // Java 8 represents a trusted lookup by passing a null caller.
    let lookup_mode = if caller.is_none() {
        LookupModeFlags::TRUSTED
    } else {
        LookupModeFlags::empty()
    };
    resolve(thread, member_self, caller, &lookup_mode, false).await
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandleNatives.resolve(Ljava/lang/invoke/MemberName;Ljava/lang/Class;Z)Ljava/lang/invoke/MemberName;",
    Equal(JAVA_11)
)]
pub async fn resolve_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let speculative_resolve = parameters.pop_bool()?;
    let caller = parameters.pop()?;
    let caller = if caller.is_null() {
        None
    } else {
        let caller = get_class_no_init(&*thread, &caller).await?;
        Some(caller)
    };
    let member_self = parameters.pop()?;
    // Before Java 17 the native contract did not carry lookup modes. The JDK represents a
    // trusted lookup by passing a null caller (Lookup.lookupClassOrNull()).
    let lookup_mode = if caller.is_none() {
        LookupModeFlags::TRUSTED
    } else {
        // The Java lookup applies its own modes. Native resolution checks the caller's nest.
        LookupModeFlags::PRIVATE
    };
    resolve(
        thread,
        member_self,
        caller,
        &lookup_mode,
        speculative_resolve,
    )
    .await
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandleNatives.resolve(Ljava/lang/invoke/MemberName;Ljava/lang/Class;IZ)Ljava/lang/invoke/MemberName;",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn resolve_2<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let speculative_resolve = parameters.pop_bool()?;
    let lookup_mode = LookupModeFlags::from_bits_truncate(parameters.pop_int()?);
    let caller = parameters.pop()?;
    let caller = if caller.is_null() {
        None
    } else {
        let caller = get_class_no_init(&*thread, &caller).await?;
        Some(caller)
    };
    let member_self = parameters.pop()?;
    resolve(
        thread,
        member_self,
        caller,
        &lookup_mode,
        speculative_resolve,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool};

    #[test]
    fn test_potential_and_common_interfaces_tables() {
        assert_eq!(
            get_potential_interfaces_from_method_name("noDollar"),
            [] as [&str; 0]
        );
        for name in [
            "lambda$andThen$0",
            "lambda$compose$0",
            "lambda$negate$0",
            "lambda$and$0",
            "lambda$or$0",
            "lambda$identity$0",
        ] {
            assert_ne!(
                get_potential_interfaces_from_method_name(name),
                [] as [&str; 0]
            );
        }
        assert_eq!(
            get_potential_interfaces_from_method_name("lambda$other$0"),
            [] as [&str; 0]
        );

        for name in [
            "stream",
            "parallelStream",
            "iterator",
            "forEach",
            "spliterator",
            "getTypeName",
        ] {
            assert_ne!(get_common_interfaces_for_method(name), [] as [&str; 0]);
        }
        assert_eq!(
            get_common_interfaces_for_method("unknownMethod"),
            [] as [&str; 0]
        );
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_resolve_holder_methods_and_interface_searches() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        // 1. resolve_holder_methods: synthetic method on holder class vs error on Object
        let holder = thread
            .class("java/lang/invoke/DirectMethodHandle$Holder")
            .await?;
        let synth = resolve_holder_methods(holder, "syntheticTestOp", "(I)I")?;
        assert_eq!(synth.name(), "syntheticTestOp");
        let obj = thread.class("java/lang/Object").await?;
        assert!(resolve_holder_methods(obj, "doesNotExist", "()V").is_err());

        // 2. find_lambda_method_in_interfaces via param descriptor, interface of param, and name table
        let func_cls = thread.class("java/util/function/Function").await?;
        if let Some(m) = func_cls
            .methods()
            .into_iter()
            .find(|m| m.name().starts_with("lambda$andThen"))
        {
            let found = find_lambda_method_in_interfaces(
                &*thread,
                &["Ljava/util/function/Function;".to_string()],
                m.name(),
                m.descriptor(),
            )
            .await?;
            assert!(found.is_some());
            // Without matching param -> falls through to get_potential_interfaces_from_method_name
            let found_by_name =
                find_lambda_method_in_interfaces(&*thread, &[], m.name(), m.descriptor()).await?;
            assert!(found_by_name.is_some());
        }
        assert!(
            find_lambda_method_in_interfaces(
                &*thread,
                &["Ljava/lang/String;".to_string()],
                "lambda$missing$0",
                "()V"
            )
            .await?
            .is_none()
        );

        // 3. find_interface_method_from_params (direct, interface, super-interface, common name)
        assert!(
            find_interface_method_from_params(
                &*thread,
                &["Ljava/lang/String;".to_string()],
                "length",
                "()I"
            )
            .await?
            .is_some()
        );
        assert!(
            find_interface_method_from_params(
                &*thread,
                &["Ljava/io/ObjectInputStream;".to_string()],
                "readInt",
                "()I"
            )
            .await?
            .is_some()
        );
        assert!(
            find_interface_method_from_params(
                &*thread,
                &[],
                "stream",
                "()Ljava/util/stream/Stream;"
            )
            .await?
            .is_some()
        );
        assert!(
            find_interface_method_from_params(
                &*thread,
                &["Ljava/lang/String;".to_string()],
                "noSuchIfaceMethod",
                "()V"
            )
            .await?
            .is_none()
        );

        // 4. search_all_loaded_interfaces finds default method on a loaded synthetic interface
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("TestDefaultIfaceSearch")?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let m_name = cp.add_utf8("uniqueDefaultSearchMethod")?;
        let m_desc = cp.add_utf8("()V")?;
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC
                | ClassAccessFlags::INTERFACE
                | ClassAccessFlags::ABSTRACT,
            constant_pool: cp,
            this_class: this_cls,
            super_class: super_cls,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: m_name,
                descriptor_index: m_desc,
                attributes: Vec::new(),
            }],
            ..Default::default()
        };
        let iface = Class::from(None, cf)?;
        thread.register_class(iface).await?;
        assert!(
            search_all_loaded_interfaces(&*thread, "uniqueDefaultSearchMethod", "()V")
                .await?
                .is_some()
        );
        assert!(
            search_all_loaded_interfaces(&*thread, "trulyAbsentDefaultMethod", "()V")
                .await?
                .is_none()
        );
        Ok(())
    }
}
