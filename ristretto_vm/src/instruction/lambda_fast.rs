//! Native Rust fast path for `java/lang/invoke/LambdaMetafactory.metafactory` `invokedynamic`
//! call sites.
//!
//! Standard JDK lambda linkage runs two expensive Java paths on cold startup:
//! 1. `InnerClassLambdaMetafactory.spinInnerClass()` (~5.4 ms cold), which loads ~100
//!    `java.lang.classfile` classes just to emit a ~350-byte hidden class.
//! 2. `MethodHandles.constant(...)` / `BoundMethodHandle` / `LambdaForm` (~4.9 ms cold), which
//!    spins additional hidden `Species_L` / `LambdaForm$MH` classes via `InvokerBytecodeGenerator`.
//!
//! Because `invokedynamic` never exposes the intermediate `ConstantCallSite` or `MethodHandle`
//! wrapper to Java callers, this module validates standard `LambdaMetafactory.metafactory` sites,
//! builds the identical hidden nestmate `ClassFile` directly in Rust, registers and initializes it
//! on the caller's classloader/module/nest, and returns either:
//! - [`ResolvedCallSite::LambdaConstant`] for non-capturing lambdas (singleton instance), or
//! - [`ResolvedCallSite::LambdaConstruct`] for capturing lambdas (`(Arc<Class>, Arc<Method>)`).
//!
//! Any non-standard, invalid, serializable, cross-package `protected`, hidden-caller, or
//! classfile-dumping site returns `Ok(None)` and falls straight through to the standard Java
//! `LambdaMetafactory.metafactory` bootstrap path so all edge cases and exception messages remain
//! 100% identical to `OpenJDK`.

use crate::call_site_cache::ResolvedCallSite;
use crate::instruction::invokedynamic::resolve_bootstrap_class;
use crate::instruction::method_resolver::resolve_symbolic_method;
use crate::thread::Thread;
use crate::{JavaObject, Result};
use ahash::AHashMap;
use ristretto_classfile::attributes::{Attribute, BootstrapMethod, Instruction};
use ristretto_classfile::{
    BaseType, CONSTRUCTOR_NAME, ClassAccessFlags, ClassFile, Constant, ConstantPool, Field,
    FieldAccessFlags, FieldType, Method, MethodAccessFlags, ReferenceKind,
};
use ristretto_classloader::{Class, GcObject, Value};
use ristretto_intrinsics::java::lang::invoke::methodhandlenatives::{
    LookupModeFlags, check_method_access,
};
use ristretto_types::Assignable;
use std::sync::Arc;

const LAMBDA_METAFACTORY_CLASS: &str = "java/lang/invoke/LambdaMetafactory";
const LAMBDA_METAFACTORY_METHOD: &str = "metafactory";
const LAMBDA_METAFACTORY_DESC: &str = "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;";

/// Returns `true` if `method` is annotated with `@CallerSensitive`.
fn is_caller_sensitive(class: &Class, method: &ristretto_classloader::Method) -> bool {
    let class_file = method
        .class_file()
        .cloned()
        .unwrap_or_else(|| class.current_class_file());
    let cp = &class_file.constant_pool;
    for attr in &method.definition().attributes {
        let (Attribute::RuntimeVisibleAnnotations { annotations, .. }
        | Attribute::RuntimeInvisibleAnnotations { annotations, .. }) = attr
        else {
            continue;
        };
        for ann in annotations {
            if let Ok(ann_type) = cp.try_get_utf8(ann.type_index)
                && (ann_type == "Ljdk/internal/reflect/CallerSensitive;"
                    || ann_type == "Lsun/reflect/CallerSensitive;")
            {
                return true;
            }
        }
    }
    false
}

/// Returns `true` if `error` is a non-throwable VM control-flow signal that must propagate
/// unchanged rather than being wrapped into a Java throwable or converted into a fallback value.
const fn is_control_flow_error(error: &crate::Error) -> bool {
    matches!(
        error,
        crate::Error::Exit(_)
            | crate::Error::ContinuationYield
            | crate::Error::ContinuationPreempt { .. }
    )
}

/// Wraps a failure from defining/initializing the hidden lambda proxy class into
/// `java.lang.InternalError(Throwable)` matching `InnerClassLambdaMetafactory.generateInnerClass`
/// (and wraps in `BootstrapMethodError` on Java 8 matching JVMS §5.4.3.6).
async fn wrap_lambda_define_error(thread: &Arc<Thread>, error: crate::Error) -> crate::Error {
    if is_control_flow_error(&error) {
        return error;
    }
    let cause = match super::convert_error_to_throwable(thread, error).await {
        Ok(cause) => cause,
        Err(err) if is_control_flow_error(&err) => return err,
        Err(_) => {
            return crate::Error::InternalError(
                "Failed to convert lambda definition error to Throwable".to_owned(),
            );
        }
    };
    let internal_error = match thread
        .object("java/lang/InternalError", "Ljava/lang/Throwable;", &[cause])
        .await
    {
        Ok(obj) => obj,
        Err(err) if is_control_flow_error(&err) => return err,
        Err(_) => {
            return crate::Error::InternalError(
                "Failed to instantiate java.lang.InternalError".to_owned(),
            );
        }
    };
    if let Ok(vm) = thread.vm()
        && *vm.java_class_file_version() <= ristretto_classfile::JAVA_8
    {
        let msg = match "CallSite bootstrap method initialization exception"
            .to_object(thread)
            .await
        {
            Ok(msg) => msg,
            Err(err) if is_control_flow_error(&err) => return err,
            Err(_) => return crate::Error::Throwable(internal_error),
        };
        match thread
            .object(
                "java/lang/BootstrapMethodError",
                "Ljava/lang/String;Ljava/lang/Throwable;",
                &[msg, internal_error.clone()],
            )
            .await
        {
            Ok(bme) => return crate::Error::Throwable(bme),
            Err(err) if is_control_flow_error(&err) => return err,
            Err(_) => {}
        }
    }
    crate::Error::Throwable(internal_error)
}

/// Wraps a failure from instantiating the zero-arg lambda singleton into
/// `LambdaConversionException` -> `BootstrapMethodError` matching
/// `InnerClassLambdaMetafactory.buildCallSite` and `invokedynamic` BSM exception wrapping.
async fn wrap_lambda_init_error(thread: &Arc<Thread>, error: crate::Error) -> crate::Error {
    if is_control_flow_error(&error) {
        return error;
    }
    let cause = match super::convert_error_to_throwable(thread, error).await {
        Ok(cause) => cause,
        Err(err) if is_control_flow_error(&err) => return err,
        Err(_) => {
            return crate::Error::InternalError(
                "Failed to convert lambda constructor error to Throwable".to_owned(),
            );
        }
    };
    let lce = match "Exception instantiating lambda object"
        .to_object(thread)
        .await
    {
        Ok(msg) => match thread
            .object(
                "java/lang/invoke/LambdaConversionException",
                "Ljava/lang/String;Ljava/lang/Throwable;",
                &[msg, cause.clone()],
            )
            .await
        {
            Ok(obj) => obj,
            Err(err) if is_control_flow_error(&err) => return err,
            Err(_) => cause,
        },
        Err(err) if is_control_flow_error(&err) => return err,
        Err(_) => cause,
    };
    let msg = match "CallSite bootstrap method initialization exception"
        .to_object(thread)
        .await
    {
        Ok(msg) => msg,
        Err(err) if is_control_flow_error(&err) => return err,
        Err(_) => return crate::Error::Throwable(lce),
    };
    match thread
        .object(
            "java/lang/BootstrapMethodError",
            "Ljava/lang/String;Ljava/lang/Throwable;",
            &[msg, lce.clone()],
        )
        .await
    {
        Ok(bme) => crate::Error::Throwable(bme),
        Err(err) if is_control_flow_error(&err) => err,
        Err(_) => crate::Error::Throwable(lce),
    }
}

/// Returns `true` if any JDK lambda debugging or lazy-init system property is enabled in the
/// startup CLI system properties.
fn startup_lambda_fast_path_disabled(vm: &crate::VM) -> bool {
    let props = vm.system_properties();
    props.contains_key("jdk.invoke.LambdaMetafactory.dumpProxyClassFiles")
        || props.contains_key("jdk.internal.lambda.dumpProxyClasses")
        || props.contains_key("java.system.class.loader")
        || props
            .get("jdk.internal.lambda.disableEagerInitialization")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

/// Returns `true` if live `java.lang.System.props` enables proxy dumping or lazy lambda
/// initialization (or has been replaced with a custom/defaulted `Properties` instance).
async fn live_lambda_properties_disabled(
    thread: &Arc<Thread>,
    vm: &crate::VM,
    bootstrap_loader: &Arc<ristretto_classloader::ClassLoader>,
) -> Result<bool> {
    if vm.is_initializing() {
        return Ok(false);
    }
    let Ok(system_name) = ristretto_classfile::JavaStr::try_from_str("java/lang/System") else {
        return Ok(true);
    };
    let Some(system_class) = bootstrap_loader.find_loaded_local_sync(system_name) else {
        return Ok(false);
    };
    let Ok(props_val) = system_class.static_value("props") else {
        return Ok(false);
    };
    if props_val.is_null() {
        return Ok(false);
    }
    let is_plain_properties = {
        let Ok(obj) = props_val.as_object_ref() else {
            return Ok(true);
        };
        obj.class().name() == "java/util/Properties"
            && obj.value("defaults").is_ok_and(|d| d.is_null())
    };
    if !is_plain_properties {
        return Ok(true);
    }
    for (key, require_true) in [
        ("jdk.invoke.LambdaMetafactory.dumpProxyClassFiles", false),
        ("jdk.internal.lambda.dumpProxyClasses", false),
        ("jdk.internal.lambda.disableEagerInitialization", true),
    ] {
        let key_val = vm.string_pool().intern(thread, key).await?;
        let entry_value = match thread
            .try_invoke(
                "java/util/Properties",
                "getProperty(Ljava/lang/String;)Ljava/lang/String;",
                &[props_val.clone(), key_val],
            )
            .await
        {
            Ok(value) => value,
            Err(err) if is_control_flow_error(&err) => return Err(err),
            Err(_) => return Ok(true),
        };
        if !entry_value.is_null() {
            if !require_true {
                return Ok(true);
            }
            if entry_value
                .as_string()
                .map_or(true, |v| v.eq_ignore_ascii_case("true"))
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Returns `true` if `caller` is loaded strictly through standard built-in VM loaders that
/// unconditionally delegate `java.lang.invoke.LambdaMetafactory` to the bootstrap loader.
async fn caller_uses_builtin_delegation(caller: &Arc<Class>) -> Result<bool> {
    let mut current = caller.class_loader()?;
    while let Some(loader) = current {
        if loader.loader_type().is_none()
            && !(loader.name() == "jar" && loader.object().await.is_none())
        {
            return Ok(false);
        }
        current = loader.parent().await;
    }
    Ok(true)
}

/// Returns `true` if `sam_name` is a valid JVMS §4.2.2 unqualified method name.
fn is_valid_sam_name(sam_name: &str) -> bool {
    !sam_name.is_empty()
        && !sam_name
            .bytes()
            .any(|b| matches!(b, b'.' | b';' | b'[' | b'/' | b'<' | b'>'))
}

/// Returns the internal class name (`"java/lang/String"` or `"[I"`) for reference `FieldType`s.
fn field_type_class_name(ft: &FieldType) -> Option<String> {
    match ft {
        FieldType::Object(name) => Some(name.to_str_lossy().into_owned()),
        FieldType::Array(_) => Some(ft.descriptor()),
        FieldType::Base(_) => None,
    }
}

/// Returns the JVM operand/local slot width of a `FieldType`.
const fn slot_width(ft: &FieldType) -> u16 {
    match ft {
        FieldType::Base(BaseType::Long | BaseType::Double) => 2,
        _ => 1,
    }
}

/// Returns the primitive `BaseType` corresponding to a boxed wrapper `FieldType`, if any.
fn wrapper_primitive(ft: &FieldType) -> Option<BaseType> {
    let FieldType::Object(name) = ft else {
        return None;
    };
    match name.to_str_lossy().as_ref() {
        "java/lang/Boolean" => Some(BaseType::Boolean),
        "java/lang/Byte" => Some(BaseType::Byte),
        "java/lang/Character" => Some(BaseType::Char),
        "java/lang/Short" => Some(BaseType::Short),
        "java/lang/Integer" => Some(BaseType::Int),
        "java/lang/Long" => Some(BaseType::Long),
        "java/lang/Float" => Some(BaseType::Float),
        "java/lang/Double" => Some(BaseType::Double),
        _ => None,
    }
}

/// Returns the boxed wrapper internal class name for a primitive `BaseType`.
const fn wrapper_class_name(prim: BaseType) -> &'static str {
    match prim {
        BaseType::Boolean => "java/lang/Boolean",
        BaseType::Byte => "java/lang/Byte",
        BaseType::Char => "java/lang/Character",
        BaseType::Short => "java/lang/Short",
        BaseType::Int => "java/lang/Integer",
        BaseType::Long => "java/lang/Long",
        BaseType::Float => "java/lang/Float",
        BaseType::Double => "java/lang/Double",
    }
}

/// Returns `true` if JLS §5.1.2 primitive widening (or identity) allows `from -> to`.
const fn is_primitive_widening(from: BaseType, to: BaseType) -> bool {
    if matches!(
        (from, to),
        (BaseType::Boolean, BaseType::Boolean)
            | (BaseType::Byte, BaseType::Byte)
            | (BaseType::Short, BaseType::Short)
            | (BaseType::Char, BaseType::Char)
            | (BaseType::Int, BaseType::Int)
            | (BaseType::Long, BaseType::Long)
            | (BaseType::Float, BaseType::Float)
            | (BaseType::Double, BaseType::Double)
    ) {
        return true;
    }
    matches!(
        (from, to),
        (
            BaseType::Byte,
            BaseType::Short | BaseType::Int | BaseType::Long | BaseType::Float | BaseType::Double
        ) | (
            BaseType::Short | BaseType::Char,
            BaseType::Int | BaseType::Long | BaseType::Float | BaseType::Double
        ) | (
            BaseType::Int,
            BaseType::Long | BaseType::Float | BaseType::Double
        ) | (BaseType::Long, BaseType::Float | BaseType::Double)
            | (BaseType::Float, BaseType::Double)
    )
}

/// Checks if a `BootstrapMethod` targets `java/lang/invoke/LambdaMetafactory.metafactory`
/// with 3 unpatched static arguments (`MethodType`, `MethodHandle`, `MethodType`).
struct ParsedLambdaBsm {
    sam_desc: String,
    impl_kind: ReferenceKind,
    impl_ref_idx: u16,
    inst_desc: String,
}

fn parse_lambda_bsm(
    caller: &Class,
    pool: &ConstantPool<'_>,
    bootstrap: &BootstrapMethod,
) -> Option<ParsedLambdaBsm> {
    if caller
        .constant_pool_patch(bootstrap.bootstrap_method_ref)
        .ok()?
        .is_some()
    {
        return None;
    }
    let [arg0, arg1, arg2] = bootstrap.arguments.as_slice() else {
        return None;
    };
    for &arg_idx in &bootstrap.arguments {
        if caller.constant_pool_patch(arg_idx).ok()?.is_some() {
            return None;
        }
    }

    let (ReferenceKind::InvokeStatic, bsm_ref_idx) = pool
        .try_get_method_handle(bootstrap.bootstrap_method_ref)
        .ok()?
    else {
        return None;
    };
    let Constant::MethodRef {
        class_index,
        name_and_type_index,
    } = pool.try_get(*bsm_ref_idx).ok()?
    else {
        return None;
    };
    if pool.try_get_class(*class_index).ok()?.to_str_lossy() != LAMBDA_METAFACTORY_CLASS {
        return None;
    }
    let (bsm_name_idx, bsm_desc_idx) = pool.try_get_name_and_type(*name_and_type_index).ok()?;
    if pool.try_get_utf8(*bsm_name_idx).ok()?.to_str_lossy() != LAMBDA_METAFACTORY_METHOD
        || pool.try_get_utf8(*bsm_desc_idx).ok()?.to_str_lossy() != LAMBDA_METAFACTORY_DESC
    {
        return None;
    }

    let Constant::MethodType(sam_desc_idx) = pool.try_get(*arg0).ok()? else {
        return None;
    };
    let Constant::MethodHandle {
        reference_kind,
        reference_index,
    } = pool.try_get(*arg1).ok()?
    else {
        return None;
    };
    let Constant::MethodType(inst_desc_idx) = pool.try_get(*arg2).ok()? else {
        return None;
    };

    if !matches!(
        reference_kind,
        ReferenceKind::InvokeStatic
            | ReferenceKind::InvokeVirtual
            | ReferenceKind::InvokeInterface
            | ReferenceKind::InvokeSpecial
            | ReferenceKind::NewInvokeSpecial
    ) {
        return None;
    }

    let sam_desc = pool
        .try_get_utf8(*sam_desc_idx)
        .ok()?
        .to_str_lossy()
        .into_owned();
    let inst_desc = pool
        .try_get_utf8(*inst_desc_idx)
        .ok()?
        .to_str_lossy()
        .into_owned();

    Some(ParsedLambdaBsm {
        sam_desc,
        impl_kind: *reference_kind,
        impl_ref_idx: *reference_index,
        inst_desc,
    })
}

/// Resolves every reference class appearing in `ft` (if any) into `cache` using the caller's
/// classloader and JVMS bootstrap class access rules. Returns `Ok(false)` on any resolution or
/// access error so the standard Java path throws and caches the exact `LinkageError`.
async fn ensure_type_class_resolved(
    thread: &Thread,
    caller: &Arc<Class>,
    ft: &FieldType,
    cache: &mut AHashMap<String, Arc<Class>>,
) -> Result<bool> {
    let Some(name) = field_type_class_name(ft) else {
        return Ok(true);
    };
    if cache.contains_key(&name) {
        return Ok(true);
    }
    let java_name = ristretto_classfile::JavaStr::cow_from_str(&name);
    match resolve_bootstrap_class(thread, caller, &java_name).await {
        Ok(cls) => {
            cache.insert(name, cls);
            Ok(true)
        }
        Err(err) if is_control_flow_error(&err) => Err(err),
        Err(_) => Ok(false),
    }
}

/// Checks Java `to.isAssignableFrom(from)` for descriptor `FieldType`s (exact equality for
/// primitives; reference assignability for object/array types).
async fn is_assignable_type(
    thread: &Thread,
    classes: &AHashMap<String, Arc<Class>>,
    from: &FieldType,
    to: &FieldType,
) -> Result<bool> {
    if from == to {
        return Ok(true);
    }
    if matches!(from, FieldType::Base(_)) || matches!(to, FieldType::Base(_)) {
        return Ok(false);
    }
    let (Some(from_name), Some(to_name)) = (field_type_class_name(from), field_type_class_name(to))
    else {
        return Ok(false);
    };
    let (Some(from_cls), Some(to_cls)) = (classes.get(&from_name), classes.get(&to_name)) else {
        return Ok(false);
    };
    to_cls.is_assignable_from(thread, from_cls).await
}

/// Checks `AbstractValidatingLambdaMetafactory.isAdaptableTo(from, to, strict)`.
async fn is_adaptable_to(
    thread: &Thread,
    classes: &AHashMap<String, Arc<Class>>,
    from: &FieldType,
    to: &FieldType,
    strict: bool,
) -> Result<bool> {
    if from == to {
        return Ok(true);
    }
    match (from, to) {
        (FieldType::Base(f), FieldType::Base(t)) => Ok(is_primitive_widening(*f, *t)),
        (FieldType::Base(f), _) => {
            // Primitive -> reference: wrapper(f) must be assignable to `to`.
            let Some(to_name) = field_type_class_name(to) else {
                return Ok(false);
            };
            let Some(to_cls) = classes.get(&to_name) else {
                return Ok(false);
            };
            let wrapper_cls = thread.class(wrapper_class_name(*f)).await?;
            to_cls.is_assignable_from(thread, &wrapper_cls).await
        }
        (_, FieldType::Base(t)) => {
            // OpenJDK checks primitive wrapper unboxing+widening BEFORE `if (strict) return false;`.
            if let Some(from_prim) = wrapper_primitive(from) {
                return Ok(is_primitive_widening(from_prim, *t));
            }
            if strict {
                return Ok(false);
            }
            let Some(from_name) = field_type_class_name(from) else {
                return Ok(false);
            };
            let Some(from_cls) = classes.get(&from_name) else {
                return Ok(false);
            };
            let required_cls_name = match t {
                BaseType::Boolean => "java/lang/Boolean",
                BaseType::Char => "java/lang/Character",
                _ => "java/lang/Number",
            };
            let required_cls = thread.class(required_cls_name).await?;
            from_cls.is_assignable_from(thread, &required_cls).await
        }
        (_, _) => {
            if !strict {
                return Ok(true);
            }
            let (Some(from_name), Some(to_name)) =
                (field_type_class_name(from), field_type_class_name(to))
            else {
                return Ok(false);
            };
            let (Some(from_cls), Some(to_cls)) = (classes.get(&from_name), classes.get(&to_name))
            else {
                return Ok(false);
            };
            to_cls.is_assignable_from(thread, from_cls).await
        }
    }
}

/// Checks whether a captured argument at index `cap_idx` satisfies `OpenJDK`
/// `AbstractValidatingLambdaMetafactory.validateMetafactoryArgs()`:
/// subtyping is allowed ONLY for captured index `0` of an instance method (non-primitive receiver
/// assignable to `impl_owner`); every other captured argument requires exact type equality.
async fn is_captured_arg_compatible(
    thread: &Thread,
    classes: &AHashMap<String, Arc<Class>>,
    cap: &FieldType,
    impl_param: &FieldType,
    is_instance_receiver: bool,
) -> Result<bool> {
    if is_instance_receiver {
        if matches!(cap, FieldType::Base(_)) {
            return Ok(false);
        }
        return is_assignable_type(thread, classes, cap, impl_param).await;
    }
    Ok(cap == impl_param)
}

/// Helper that emits JVM instructions while tracking exact operand stack height (`max_stack`).
struct CodeEmitter {
    code: Vec<Instruction>,
    cur_stack: i32,
    max_stack: i32,
}

impl CodeEmitter {
    fn new() -> Self {
        Self {
            code: Vec::with_capacity(16),
            cur_stack: 0,
            max_stack: 0,
        }
    }

    fn emit(&mut self, instr: Instruction, delta: i32) {
        self.code.push(instr);
        self.cur_stack += delta;
        if self.cur_stack > self.max_stack {
            self.max_stack = self.cur_stack;
        }
    }

    fn emit_load(&mut self, ft: &FieldType, slot: u16) {
        let instr = match ft {
            FieldType::Base(
                BaseType::Boolean
                | BaseType::Byte
                | BaseType::Char
                | BaseType::Short
                | BaseType::Int,
            ) => match slot {
                0 => Instruction::Iload_0,
                1 => Instruction::Iload_1,
                2 => Instruction::Iload_2,
                3 => Instruction::Iload_3,
                s => match u8::try_from(s) {
                    Ok(b) => Instruction::Iload(b),
                    Err(_) => Instruction::Iload_w(s),
                },
            },
            FieldType::Base(BaseType::Long) => match slot {
                0 => Instruction::Lload_0,
                1 => Instruction::Lload_1,
                2 => Instruction::Lload_2,
                3 => Instruction::Lload_3,
                s => match u8::try_from(s) {
                    Ok(b) => Instruction::Lload(b),
                    Err(_) => Instruction::Lload_w(s),
                },
            },
            FieldType::Base(BaseType::Float) => match slot {
                0 => Instruction::Fload_0,
                1 => Instruction::Fload_1,
                2 => Instruction::Fload_2,
                3 => Instruction::Fload_3,
                s => match u8::try_from(s) {
                    Ok(b) => Instruction::Fload(b),
                    Err(_) => Instruction::Fload_w(s),
                },
            },
            FieldType::Base(BaseType::Double) => match slot {
                0 => Instruction::Dload_0,
                1 => Instruction::Dload_1,
                2 => Instruction::Dload_2,
                3 => Instruction::Dload_3,
                s => match u8::try_from(s) {
                    Ok(b) => Instruction::Dload(b),
                    Err(_) => Instruction::Dload_w(s),
                },
            },
            FieldType::Object(_) | FieldType::Array(_) => match slot {
                0 => Instruction::Aload_0,
                1 => Instruction::Aload_1,
                2 => Instruction::Aload_2,
                3 => Instruction::Aload_3,
                s => match u8::try_from(s) {
                    Ok(b) => Instruction::Aload(b),
                    Err(_) => Instruction::Aload_w(s),
                },
            },
        };
        self.emit(instr, i32::from(slot_width(ft)));
    }

    fn emit_widen(&mut self, from: BaseType, to: BaseType) {
        let from_loadable = match from {
            BaseType::Boolean | BaseType::Byte | BaseType::Char | BaseType::Short => BaseType::Int,
            other => other,
        };
        let to_loadable = match to {
            BaseType::Boolean | BaseType::Byte | BaseType::Char | BaseType::Short => BaseType::Int,
            other => other,
        };
        if from_loadable == to_loadable {
            return;
        }
        match (from_loadable, to_loadable) {
            (BaseType::Int, BaseType::Long) => self.emit(Instruction::I2l, 1),
            (BaseType::Int, BaseType::Float) => self.emit(Instruction::I2f, 0),
            (BaseType::Int, BaseType::Double) => self.emit(Instruction::I2d, 1),
            (BaseType::Long, BaseType::Float) => self.emit(Instruction::L2f, -1),
            (BaseType::Long, BaseType::Double) => self.emit(Instruction::L2d, 0),
            (BaseType::Float, BaseType::Double) => self.emit(Instruction::F2d, 1),
            _ => {}
        }
    }

    fn emit_box(&mut self, pool: &mut ConstantPool<'static>, prim: BaseType) -> Result<()> {
        let (owner, desc, delta) = match prim {
            BaseType::Boolean => ("java/lang/Boolean", "(Z)Ljava/lang/Boolean;", 0),
            BaseType::Byte => ("java/lang/Byte", "(B)Ljava/lang/Byte;", 0),
            BaseType::Char => ("java/lang/Character", "(C)Ljava/lang/Character;", 0),
            BaseType::Short => ("java/lang/Short", "(S)Ljava/lang/Short;", 0),
            BaseType::Int => ("java/lang/Integer", "(I)Ljava/lang/Integer;", 0),
            BaseType::Long => ("java/lang/Long", "(J)Ljava/lang/Long;", -1),
            BaseType::Float => ("java/lang/Float", "(F)Ljava/lang/Float;", 0),
            BaseType::Double => ("java/lang/Double", "(D)Ljava/lang/Double;", -1),
        };
        let cls_idx = pool.add_class(owner)?;
        let mr_idx = pool.add_method_ref(cls_idx, "valueOf", desc)?;
        self.emit(Instruction::Invokestatic(mr_idx), delta);
        Ok(())
    }

    fn emit_unbox(&mut self, pool: &mut ConstantPool<'static>, prim: BaseType) -> Result<()> {
        let (owner, method, desc, delta) = match prim {
            BaseType::Boolean => ("java/lang/Boolean", "booleanValue", "()Z", 0),
            BaseType::Byte => ("java/lang/Number", "byteValue", "()B", 0),
            BaseType::Char => ("java/lang/Character", "charValue", "()C", 0),
            BaseType::Short => ("java/lang/Number", "shortValue", "()S", 0),
            BaseType::Int => ("java/lang/Number", "intValue", "()I", 0),
            BaseType::Long => ("java/lang/Number", "longValue", "()J", 1),
            BaseType::Float => ("java/lang/Number", "floatValue", "()F", 0),
            BaseType::Double => ("java/lang/Number", "doubleValue", "()D", 1),
        };
        let cls_idx = pool.add_class(owner)?;
        let mr_idx = pool.add_method_ref(cls_idx, method, desc)?;
        self.emit(Instruction::Invokevirtual(mr_idx), delta);
        Ok(())
    }

    fn emit_cast_if_not_object(
        &mut self,
        pool: &mut ConstantPool<'static>,
        ft: &FieldType,
    ) -> Result<()> {
        if let Some(name) = field_type_class_name(ft)
            && name != "java/lang/Object"
        {
            let cls_idx = pool.add_class(name)?;
            self.emit(Instruction::Checkcast(cls_idx), 0);
        }
        Ok(())
    }

    /// Mirrors `OpenJDK`'s `TypeConvertingMethodAdapter.convertType(cb, arg, target, functional)`.
    ///
    /// Note that `OpenJDK` intentionally ignores `functional` whenever `arg` is primitive (only
    /// checking `target` for a boxed wrapper) and whenever `functional` is primitive (`dSrc = dArg`),
    /// matching JDK 8-25 `TypeConvertingMethodAdapter.convertType` instruction-for-instruction.
    fn emit_convert_type(
        &mut self,
        pool: &mut ConstantPool<'static>,
        arg: &FieldType,
        target: &FieldType,
        functional: &FieldType,
    ) -> Result<()> {
        if arg == target && arg == functional {
            return Ok(());
        }
        match (arg, target) {
            (FieldType::Base(arg_p), FieldType::Base(target_p)) => {
                self.emit_widen(*arg_p, *target_p);
            }
            (FieldType::Base(arg_p), _) => {
                if let Some(target_wp) = wrapper_primitive(target) {
                    self.emit_widen(*arg_p, target_wp);
                    self.emit_box(pool, target_wp)?;
                } else {
                    self.emit_box(pool, *arg_p)?;
                    self.emit_cast_if_not_object(pool, target)?;
                }
            }
            (_, FieldType::Base(target_p)) => {
                let src = if arg == functional || matches!(functional, FieldType::Base(_)) {
                    arg
                } else {
                    self.emit_cast_if_not_object(pool, functional)?;
                    functional
                };
                if let Some(src_p) = wrapper_primitive(src) {
                    if matches!(src_p, BaseType::Char | BaseType::Boolean) {
                        self.emit_unbox(pool, src_p)?;
                        self.emit_widen(src_p, *target_p);
                    } else {
                        self.emit_unbox(pool, *target_p)?;
                    }
                } else {
                    let cast_owner = match target_p {
                        BaseType::Char => "java/lang/Character",
                        BaseType::Boolean => "java/lang/Boolean",
                        _ => "java/lang/Number",
                    };
                    let cls_idx = pool.add_class(cast_owner)?;
                    self.emit(Instruction::Checkcast(cls_idx), 0);
                    self.emit_unbox(pool, *target_p)?;
                }
            }
            (_, _) => {
                let src = if arg == functional || matches!(functional, FieldType::Base(_)) {
                    arg
                } else {
                    self.emit_cast_if_not_object(pool, functional)?;
                    functional
                };
                if src != target {
                    self.emit_cast_if_not_object(pool, target)?;
                }
            }
        }
        Ok(())
    }

    fn max_stack_u16(&self) -> Option<u16> {
        u16::try_from(self.max_stack).ok()
    }
}

/// Specification for generating the hidden lambda proxy `ClassFile`.
struct LambdaSpec<'a> {
    version: ristretto_classfile::Version,
    caller_name: &'a str,
    caller_is_interface: bool,
    code_source_url: Option<String>,
    interface_name: &'a str,
    sam_name: &'a str,
    sam_desc: &'a str,
    cap_types: &'a [FieldType],
    sam_params: &'a [FieldType],
    sam_ret: Option<&'a FieldType>,
    inst_params: &'a [FieldType],
    impl_kind: ReferenceKind,
    impl_owner_name: &'a str,
    impl_owner_is_interface: bool,
    impl_name: &'a str,
    impl_desc: &'a str,
    impl_effective_params: &'a [FieldType],
    impl_effective_ret: Option<&'a FieldType>,
}

/// Builds the hidden lambda proxy `ClassFile<'static>` and returns `(class_file, ctor_descriptor)`.
#[expect(
    clippy::too_many_lines,
    reason = "emits constant pool, captured fields, <init>, and SAM forwarding method in one linear pass"
)]
fn build_lambda_class_file(spec: &LambdaSpec<'_>) -> Result<Option<(ClassFile<'static>, String)>> {
    let mut pool = ConstantPool::default();
    let lambda_base_name = format!("{}$$Lambda", spec.caller_name);
    let this_class = pool.add_class(&lambda_base_name)?;
    let super_class = pool.add_class("java/lang/Object")?;
    let interface_idx = pool.add_class(spec.interface_name)?;
    let code_attr_name = pool.add_utf8("Code")?;
    let obj_init_ref = pool.add_method_ref(super_class, CONSTRUCTOR_NAME, "()V")?;

    // 1. Captured fields `arg$1 .. arg$k`.
    let mut fields = Vec::with_capacity(spec.cap_types.len());
    let mut field_refs = Vec::with_capacity(spec.cap_types.len());
    let mut ctor_desc = String::from("(");
    for (i, cap_ft) in spec.cap_types.iter().enumerate() {
        let field_name = format!("arg${}", i + 1);
        let field_desc = cap_ft.descriptor();
        ctor_desc.push_str(&field_desc);
        let name_index = pool.add_utf8(&field_name)?;
        let descriptor_index = pool.add_utf8(&field_desc)?;
        let field_ref = pool.add_field_ref(this_class, &field_name, &field_desc)?;
        fields.push(Field {
            access_flags: FieldAccessFlags::PRIVATE | FieldAccessFlags::FINAL,
            name_index,
            descriptor_index,
            field_type: cap_ft.clone(),
            attributes: Vec::new(),
        });
        field_refs.push(field_ref);
    }
    ctor_desc.push_str(")V");

    // 2. Constructor `<init>(cap_0..cap_{k-1})V`.
    let mut ctor_emitter = CodeEmitter::new();
    ctor_emitter.emit(Instruction::Aload_0, 1);
    ctor_emitter.emit(Instruction::Invokespecial(obj_init_ref), -1);
    let mut ctor_slot: u16 = 1;
    for (cap_ft, &field_ref) in spec.cap_types.iter().zip(&field_refs) {
        ctor_emitter.emit(Instruction::Aload_0, 1);
        ctor_emitter.emit_load(cap_ft, ctor_slot);
        let width = slot_width(cap_ft);
        ctor_emitter.emit(Instruction::Putfield(field_ref), -(1 + i32::from(width)));
        let Some(next_slot) = ctor_slot.checked_add(width).filter(|&s| s <= 255) else {
            return Ok(None);
        };
        ctor_slot = next_slot;
    }
    ctor_emitter.emit(Instruction::Return, 0);
    let Some(ctor_max_stack) = ctor_emitter.max_stack_u16() else {
        return Ok(None);
    };
    let ctor_name_index = pool.add_utf8(CONSTRUCTOR_NAME)?;
    let ctor_desc_index = pool.add_utf8(&ctor_desc)?;
    let ctor_method = Method {
        access_flags: MethodAccessFlags::PRIVATE,
        name_index: ctor_name_index,
        descriptor_index: ctor_desc_index,
        attributes: vec![Attribute::Code {
            name_index: code_attr_name,
            max_stack: ctor_max_stack,
            max_locals: ctor_slot,
            code: ctor_emitter.code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };

    // 3. Forwarding method `<sam_name><sam_desc>`.
    let mut fwd = CodeEmitter::new();
    let impl_class_idx = pool.add_class(spec.impl_owner_name)?;
    if spec.impl_kind == ReferenceKind::NewInvokeSpecial {
        fwd.emit(Instruction::New(impl_class_idx), 1);
        fwd.emit(Instruction::Dup, 1);
    }
    for (cap_ft, &field_ref) in spec.cap_types.iter().zip(&field_refs) {
        fwd.emit(Instruction::Aload_0, 1);
        fwd.emit(
            Instruction::Getfield(field_ref),
            i32::from(slot_width(cap_ft)) - 1,
        );
    }
    let cap_len = spec.cap_types.len();
    let mut sam_slot: u16 = 1;
    for (j, (sam_ft, inst_ft)) in spec.sam_params.iter().zip(spec.inst_params).enumerate() {
        let Some(target_ft) = spec.impl_effective_params.get(cap_len + j) else {
            return Ok(None);
        };
        fwd.emit_load(sam_ft, sam_slot);
        fwd.emit_convert_type(&mut pool, sam_ft, target_ft, inst_ft)?;
        let Some(next_slot) = sam_slot
            .checked_add(slot_width(sam_ft))
            .filter(|&s| s <= 255)
        else {
            return Ok(None);
        };
        sam_slot = next_slot;
    }

    // Compute invoke operand stack delta.
    let mut consumed_slots: i32 = 0;
    for ft in spec.impl_effective_params {
        consumed_slots += i32::from(slot_width(ft));
    }
    let invoke_delta = if spec.impl_kind == ReferenceKind::NewInvokeSpecial {
        // Consumes the dup'd uninitialized receiver + ctor args, pushes void (original `new` ref stays).
        -(1 + consumed_slots)
    } else {
        let pushed = spec
            .impl_effective_ret
            .map_or(0, |ft| i32::from(slot_width(ft)));
        pushed - consumed_slots
    };

    match spec.impl_kind {
        ReferenceKind::InvokeStatic => {
            let mr = if spec.impl_owner_is_interface {
                pool.add_interface_method_ref(impl_class_idx, spec.impl_name, spec.impl_desc)?
            } else {
                pool.add_method_ref(impl_class_idx, spec.impl_name, spec.impl_desc)?
            };
            fwd.emit(Instruction::Invokestatic(mr), invoke_delta);
        }
        ReferenceKind::InvokeVirtual => {
            let mr = pool.add_method_ref(impl_class_idx, spec.impl_name, spec.impl_desc)?;
            fwd.emit(Instruction::Invokevirtual(mr), invoke_delta);
        }
        ReferenceKind::InvokeInterface => {
            let Ok(count) = u8::try_from(consumed_slots) else {
                return Ok(None);
            };
            let mr =
                pool.add_interface_method_ref(impl_class_idx, spec.impl_name, spec.impl_desc)?;
            fwd.emit(Instruction::Invokeinterface(mr, count), invoke_delta);
        }
        ReferenceKind::InvokeSpecial => {
            // Private instance method on caller (nestmate): emit Java 11+ nestmate invokevirtual / invokeinterface.
            if spec.caller_is_interface {
                let Ok(count) = u8::try_from(consumed_slots) else {
                    return Ok(None);
                };
                let mr =
                    pool.add_interface_method_ref(impl_class_idx, spec.impl_name, spec.impl_desc)?;
                fwd.emit(Instruction::Invokeinterface(mr, count), invoke_delta);
            } else {
                let mr = pool.add_method_ref(impl_class_idx, spec.impl_name, spec.impl_desc)?;
                fwd.emit(Instruction::Invokevirtual(mr), invoke_delta);
            }
        }
        ReferenceKind::NewInvokeSpecial => {
            let mr = pool.add_method_ref(impl_class_idx, spec.impl_name, spec.impl_desc)?;
            fwd.emit(Instruction::Invokespecial(mr), invoke_delta);
        }
        _ => return Ok(None),
    }

    // Return conversion + return instruction.
    match spec.sam_ret {
        None => {
            if let Some(impl_ret) = spec.impl_effective_ret {
                if slot_width(impl_ret) == 2 {
                    fwd.emit(Instruction::Pop2, -2);
                } else {
                    fwd.emit(Instruction::Pop, -1);
                }
            }
            fwd.emit(Instruction::Return, 0);
        }
        Some(sr) => {
            let Some(mr) = spec.impl_effective_ret else {
                return Ok(None);
            };
            // Match `OpenJDK`'s `InnerClassLambdaMetafactory` (`ForwardingMethodGenerator` in
            // JDK 8/17/21 and `forwardingMethod` in JDK 25), which intentionally passes
            // `(implReturnClass, samReturnClass, samReturnClass)` — NOT `instantiatedMethodType`'s
            // return type — so raw-type callers receive erased returns without extra `checkcast`.
            fwd.emit_convert_type(&mut pool, mr, sr, sr)?;
            let ret_instr = match sr {
                FieldType::Base(
                    BaseType::Boolean
                    | BaseType::Byte
                    | BaseType::Char
                    | BaseType::Short
                    | BaseType::Int,
                ) => Instruction::Ireturn,
                FieldType::Base(BaseType::Long) => Instruction::Lreturn,
                FieldType::Base(BaseType::Float) => Instruction::Freturn,
                FieldType::Base(BaseType::Double) => Instruction::Dreturn,
                FieldType::Object(_) | FieldType::Array(_) => Instruction::Areturn,
            };
            fwd.emit(ret_instr, -i32::from(slot_width(sr)));
        }
    }

    let Some(fwd_max_stack) = fwd.max_stack_u16() else {
        return Ok(None);
    };
    let sam_name_index = pool.add_utf8(spec.sam_name)?;
    let sam_desc_index = pool.add_utf8(spec.sam_desc)?;
    let sam_method = Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: sam_name_index,
        descriptor_index: sam_desc_index,
        attributes: vec![Attribute::Code {
            name_index: code_attr_name,
            max_stack: fwd_max_stack,
            max_locals: sam_slot,
            code: fwd.code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };

    let class_file = ClassFile {
        version: spec.version,
        constant_pool: pool,
        access_flags: ClassAccessFlags::FINAL
            | ClassAccessFlags::SUPER
            | ClassAccessFlags::SYNTHETIC,
        this_class,
        super_class,
        interfaces: vec![interface_idx],
        fields,
        methods: vec![ctor_method, sam_method],
        attributes: Vec::new(),
        code_source_url: spec.code_source_url.clone(),
    };

    Ok(Some((class_file, ctor_desc)))
}

/// Attempts to link a standard `java/lang/invoke/LambdaMetafactory.metafactory` `invokedynamic`
/// call site directly in native Rust, bypassing both `InnerClassLambdaMetafactory`
/// (`java.lang.classfile`) and `MethodHandles.constant`/`BoundMethodHandle`/`LambdaForm`.
///
/// Returns `Ok(None)` for any non-lambda, non-standard, invalid, serializable, hidden-caller,
/// cross-package `protected`, or proxy-dumping site so the standard Java bootstrap path runs
/// unchanged.
#[expect(
    clippy::too_many_lines,
    reason = "validates LambdaMetafactory.metafactory BSM, resolves types, generates hidden class, and instantiates singleton"
)]
pub(super) async fn try_link_lambda_metafactory(
    thread: &Arc<Thread>,
    caller: &Arc<Class>,
    class_file: &ClassFile<'static>,
    bootstrap: &BootstrapMethod,
    sam_name: &str,
    factory_descriptor: &str,
) -> Result<Option<ResolvedCallSite>> {
    if caller.is_hidden() || caller.dynamic_nest_host().is_some() {
        return Ok(None);
    }
    if !is_valid_sam_name(sam_name) {
        return Ok(None);
    }

    let vm = thread.vm()?;
    // JEP 371 hidden classes and JEP 181 nestmate private calls require Java 15+; Java 8/11
    // use pre-JEP-371 `Unsafe.defineAnonymousClass` semantics.
    if *vm.java_class_file_version() < ristretto_classfile::JAVA_15 {
        return Ok(None);
    }
    if startup_lambda_fast_path_disabled(&vm)
        || vm.is_debug_active()
        || vm.jvmti_manager().has_class_events()
        || vm.jvmti_manager().has_method_events()
        || vm.jvmti_manager().has_breakpoints()
        || !vm.configuration().java_agents().is_empty()
        || vm
            .configuration()
            .bootstrap_class_path()
            .iter()
            .next()
            .is_some()
        || vm
            .configuration()
            .patch_modules()
            .iter()
            .any(|p| p.module == "java.base")
        || ristretto_types::InstrumentationManager::try_for_vm(&*vm)
            .is_some_and(|mgr| mgr.has_active_transformers())
    {
        return Ok(None);
    }

    let pool = &class_file.constant_pool;
    let Some(parsed) = parse_lambda_bsm(caller, pool, bootstrap) else {
        return Ok(None);
    };

    if !caller_uses_builtin_delegation(caller).await?
        || thread.active_security_manager().await.is_some()
    {
        return Ok(None);
    }

    let bootstrap_loader = vm.root_class_loader().bootstrap().await?;
    for metafactory_class in [
        LAMBDA_METAFACTORY_CLASS,
        "java/lang/invoke/InnerClassLambdaMetafactory",
    ] {
        if let Ok(java_name) = ristretto_classfile::JavaStr::try_from_str(metafactory_class)
            && let Some(cls) = bootstrap_loader.find_loaded_local_sync(java_name)
            && cls.redefinition_version() != 0
        {
            return Ok(None);
        }
    }
    if live_lambda_properties_disabled(thread, &vm, &bootstrap_loader).await? {
        return Ok(None);
    }

    // Parse descriptors.
    let factory_desc_java = ristretto_classfile::JavaStr::cow_from_str(factory_descriptor);
    let Ok((cap_types, factory_ret)) = FieldType::parse_method_descriptor(&factory_desc_java)
    else {
        return Ok(None);
    };
    let Some(FieldType::Object(interface_name)) = factory_ret else {
        return Ok(None);
    };
    let sam_desc_java = ristretto_classfile::JavaStr::cow_from_str(&parsed.sam_desc);
    let Ok((sam_params, sam_ret)) = FieldType::parse_method_descriptor(&sam_desc_java) else {
        return Ok(None);
    };
    let inst_desc_java = ristretto_classfile::JavaStr::cow_from_str(&parsed.inst_desc);
    let Ok((inst_params, inst_ret)) = FieldType::parse_method_descriptor(&inst_desc_java) else {
        return Ok(None);
    };
    if sam_params.len() != inst_params.len() {
        return Ok(None);
    }

    // Resolve and validate functional interface.
    let interface_class =
        match resolve_bootstrap_class(thread, caller, interface_name.as_java_str()).await {
            Ok(cls) => cls,
            Err(err) if is_control_flow_error(&err) => return Err(err),
            Err(_) => return Ok(None),
        };
    if !interface_class.is_interface() {
        return Ok(None);
    }
    let serializable = thread.class("java/io/Serializable").await?;
    if serializable
        .is_assignable_from(thread.as_ref(), &interface_class)
        .await?
    {
        return Ok(None);
    }

    // Resolve and validate implementation method handle target.
    let (impl_class_idx, impl_nat_idx, is_interface_ref) = match pool.try_get(parsed.impl_ref_idx) {
        Ok(Constant::MethodRef {
            class_index,
            name_and_type_index,
        }) => (*class_index, *name_and_type_index, false),
        Ok(Constant::InterfaceMethodRef {
            class_index,
            name_and_type_index,
        }) => (*class_index, *name_and_type_index, true),
        _ => return Ok(None),
    };
    let Ok(impl_owner_name_java) = pool.try_get_class(impl_class_idx) else {
        return Ok(None);
    };
    let impl_owner = match resolve_bootstrap_class(thread, caller, impl_owner_name_java).await {
        Ok(cls) => cls,
        Err(err) if is_control_flow_error(&err) => return Err(err),
        Err(_) => return Ok(None),
    };
    if is_interface_ref != impl_owner.is_interface()
        || impl_owner.is_array()
        || impl_owner.is_hidden()
        || impl_owner.name() == "java/lang/invoke/MethodHandle"
        || impl_owner.name() == "java/lang/invoke/VarHandle"
    {
        return Ok(None);
    }
    let Ok((impl_name_idx, impl_desc_idx)) = pool.try_get_name_and_type(impl_nat_idx) else {
        return Ok(None);
    };
    let (Ok(impl_name_java), Ok(impl_desc_java)) = (
        pool.try_get_utf8(*impl_name_idx),
        pool.try_get_utf8(*impl_desc_idx),
    ) else {
        return Ok(None);
    };
    let impl_name = impl_name_java.to_str_lossy();
    let impl_desc = impl_desc_java.to_str_lossy();
    let Ok((impl_raw_params, impl_raw_ret)) = FieldType::parse_method_descriptor(impl_desc_java)
    else {
        return Ok(None);
    };

    let Ok(resolved) =
        resolve_symbolic_method(&impl_owner, &impl_name, &impl_desc, vm.method_registry())
    else {
        return Ok(None);
    };
    if matches!(
        resolved.declaring_class.name(),
        "java/lang/invoke/MethodHandle" | "java/lang/invoke/VarHandle"
    ) || is_caller_sensitive(&resolved.declaring_class, &resolved.method)
    {
        return Ok(None);
    }

    let impl_is_instance = match parsed.impl_kind {
        ReferenceKind::InvokeStatic => {
            if !resolved.method.is_static()
                || impl_name == CONSTRUCTOR_NAME
                || impl_name == ristretto_classfile::CLASS_INITIALIZER_NAME
            {
                return Ok(None);
            }
            false
        }
        ReferenceKind::InvokeVirtual => {
            if resolved.method.is_static()
                || resolved.method.is_private()
                || impl_owner.is_interface()
                || impl_name == CONSTRUCTOR_NAME
                || impl_name == ristretto_classfile::CLASS_INITIALIZER_NAME
            {
                return Ok(None);
            }
            true
        }
        ReferenceKind::InvokeInterface => {
            if resolved.method.is_static()
                || resolved.method.is_private()
                || !impl_owner.is_interface()
                || impl_name == CONSTRUCTOR_NAME
                || impl_name == ristretto_classfile::CLASS_INITIALIZER_NAME
            {
                return Ok(None);
            }
            true
        }
        ReferenceKind::InvokeSpecial => {
            // Only private instance methods symbolically referenced AND declared on `caller`
            // (e.g. `this::priv` / instance capturing `lambda$...`) can be invoked directly via
            // nestmate invokevirtual/invokeinterface. Super-calls, subclass refs to inherited
            // private methods, and non-private specials fall back to `useImplMethodHandle`.
            if resolved.method.is_static()
                || impl_name == CONSTRUCTOR_NAME
                || impl_name == ristretto_classfile::CLASS_INITIALIZER_NAME
                || !Arc::ptr_eq(&impl_owner, caller)
                || !Arc::ptr_eq(&resolved.declaring_class, caller)
                || !resolved.method.is_private()
            {
                return Ok(None);
            }
            true
        }
        ReferenceKind::NewInvokeSpecial => {
            if impl_name != CONSTRUCTOR_NAME
                || resolved.method.is_static()
                || impl_owner.is_interface()
                || impl_owner
                    .class_file()
                    .access_flags
                    .contains(ClassAccessFlags::ABSTRACT)
                || impl_raw_ret.is_some()
            {
                return Ok(None);
            }
            false
        }
        _ => return Ok(None),
    };

    match check_method_access(
        thread.as_ref(),
        Some(caller),
        &resolved.declaring_class,
        *resolved.method.access_flags(),
        LookupModeFlags::PRIVATE,
    )
    .await
    {
        Ok(true) => {}
        Err(err) if is_control_flow_error(&err) => return Err(err),
        Ok(false) | Err(_) => return Ok(None),
    }
    if resolved
        .method
        .access_flags()
        .contains(MethodAccessFlags::PROTECTED)
        && !caller.same_runtime_package(&resolved.declaring_class)?
    {
        return Ok(None);
    }

    // Build effective implementation signature.
    let mut impl_effective_params =
        Vec::with_capacity(impl_raw_params.len() + usize::from(impl_is_instance));
    if impl_is_instance {
        impl_effective_params.push(FieldType::Object(impl_owner.java_name().to_owned()));
    }
    impl_effective_params.extend(impl_raw_params);
    let impl_effective_ret = if parsed.impl_kind == ReferenceKind::NewInvokeSpecial {
        Some(FieldType::Object(impl_owner.java_name().to_owned()))
    } else {
        impl_raw_ret
    };

    let cap_len = cap_types.len();
    if cap_len + sam_params.len() != impl_effective_params.len() {
        return Ok(None);
    }

    // Resolve all referenced parameter and return classes through caller's loader.
    let mut resolved_classes = AHashMap::new();
    resolved_classes.insert(interface_class.name().to_owned(), interface_class.clone());
    resolved_classes.insert(impl_owner.name().to_owned(), impl_owner.clone());
    for ft in cap_types
        .iter()
        .chain(&sam_params)
        .chain(&inst_params)
        .chain(&impl_effective_params)
        .chain(sam_ret.as_ref())
        .chain(inst_ret.as_ref())
        .chain(impl_effective_ret.as_ref())
    {
        if !ensure_type_class_resolved(thread, caller, ft, &mut resolved_classes).await? {
            return Ok(None);
        }
    }

    // Validate captured arguments.
    for (i, (cap_ft, impl_ft)) in cap_types.iter().zip(&impl_effective_params).enumerate() {
        let is_instance_receiver = impl_is_instance && i == 0;
        if !is_captured_arg_compatible(
            thread,
            &resolved_classes,
            cap_ft,
            impl_ft,
            is_instance_receiver,
        )
        .await?
        {
            return Ok(None);
        }
    }

    // Validate dynamic SAM arguments (`checkDescriptor` + `validateMetafactoryArgs`).
    let has_unbound_receiver = impl_is_instance && cap_types.is_empty();
    for (j, (sam_ft, inst_ft)) in sam_params.iter().zip(&inst_params).enumerate() {
        let Some(impl_ft) = impl_effective_params.get(cap_len + j) else {
            return Ok(None);
        };
        if !is_assignable_type(thread, &resolved_classes, inst_ft, sam_ft).await? {
            return Ok(None);
        }
        if has_unbound_receiver && j == 0 {
            if matches!(inst_ft, FieldType::Base(_))
                || !is_assignable_type(thread, &resolved_classes, inst_ft, impl_ft).await?
            {
                return Ok(None);
            }
        } else if !is_adaptable_to(thread, &resolved_classes, inst_ft, impl_ft, true).await? {
            return Ok(None);
        }
    }

    // Validate return types (`checkDescriptor` + `isAdaptableToAsReturnStrict` + `isAdaptableToAsReturn`).
    match (&sam_ret, &inst_ret, &impl_effective_ret) {
        (None, None, _) => {}
        (Some(sr), Some(ir), Some(mr)) => {
            if !is_assignable_type(thread, &resolved_classes, ir, sr).await?
                || !is_adaptable_to(thread, &resolved_classes, mr, ir, true).await?
                || !is_adaptable_to(thread, &resolved_classes, mr, sr, false).await?
            {
                return Ok(None);
            }
        }
        _ => return Ok(None),
    }

    // Enforce JVMS §5.4.3.5 cross-loader type-alias checks and loading constraints when `caller`
    // and `resolved.declaring_class` have different defining loaders.
    let caller_loader = caller.class_loader()?;
    let decl_loader = resolved.declaring_class.class_loader()?;
    let same_defining_loader = match (&caller_loader, &decl_loader) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    };
    if !same_defining_loader {
        let impl_sig_types = resolved
            .method
            .parameters()
            .iter()
            .chain(resolved.method.return_type());
        for ty in impl_sig_types.clone() {
            let mut component = ty;
            while let FieldType::Array(inner) = component {
                component = inner;
            }
            let FieldType::Object(elem_name) = component else {
                continue;
            };
            let elem_key = elem_name.to_str_lossy();
            let elem_cls = if let Some(cached) = resolved_classes.get(elem_key.as_ref()) {
                Arc::clone(cached)
            } else {
                match resolve_bootstrap_class(thread, caller, elem_name).await {
                    Ok(loaded) => loaded,
                    Err(err) if is_control_flow_error(&err) => return Err(err),
                    Err(_) => return Ok(None),
                }
            };
            if elem_cls.is_primitive() || elem_cls.is_hidden() {
                continue;
            }
            if let (Some(elem_loader), Some(target_loader)) =
                (elem_cls.class_loader()?, &decl_loader)
                && Arc::ptr_eq(&elem_loader, target_loader)
            {
                continue;
            }
            let visible = match thread
                .load_referenced_class(&resolved.declaring_class, elem_cls.java_name())
                .await
            {
                Ok(loaded) => Arc::ptr_eq(&loaded, &elem_cls),
                Err(err) if is_control_flow_error(&err) => return Err(err),
                Err(_) => false,
            };
            if !visible {
                return Ok(None);
            }
        }
        if let (Some(source), Some(target)) = (&caller_loader, &decl_loader) {
            for ty in impl_sig_types {
                let mut component = ty;
                while let FieldType::Array(inner) = component {
                    component = inner;
                }
                if let FieldType::Object(elem_name) = component
                    && source.constrain(target, elem_name).is_err()
                {
                    return Ok(None);
                }
            }
        }
    }

    // Generate the hidden nestmate lambda proxy ClassFile in memory.
    let spec = LambdaSpec {
        version: *vm.java_class_file_version(),
        caller_name: caller.name(),
        caller_is_interface: caller.is_interface(),
        code_source_url: caller.class_file().code_source_url.clone(),
        interface_name: interface_class.name(),
        sam_name,
        sam_desc: &parsed.sam_desc,
        cap_types: &cap_types,
        sam_params: &sam_params,
        sam_ret: sam_ret.as_ref(),
        inst_params: &inst_params,
        impl_kind: parsed.impl_kind,
        impl_owner_name: impl_owner.name(),
        impl_owner_is_interface: impl_owner.is_interface(),
        impl_name: &impl_name,
        impl_desc: &impl_desc,
        impl_effective_params: &impl_effective_params,
        impl_effective_ret: impl_effective_ret.as_ref(),
    };
    let Some((lambda_cf, ctor_desc)) = build_lambda_class_file(&spec)? else {
        return Ok(None);
    };

    let host = match ristretto_types::method_resolution::nest_host(thread.as_ref(), caller).await {
        Ok(host) => host,
        Err(err) if is_control_flow_error(&err) => return Err(err),
        Err(_) => return Ok(None),
    };

    // Define hidden nestmate class with strong loader link (matching `InnerClassLambdaMetafactory`).
    let suffix = vm.next_hidden_class_suffix()?;
    let defining_loader = caller_loader.as_ref().map(Arc::downgrade);
    let lambda_class = Class::from_hidden_with_options(defining_loader, lambda_cf, suffix, true)?;

    let object_class = thread.class("java/lang/Object").await?;
    lambda_class.set_parent(Some(object_class))?;
    lambda_class.set_interfaces(vec![interface_class])?;
    if lambda_class.validate_hierarchy().is_err() {
        return Ok(None);
    }

    if let Some(pd) = caller.protection_domain()? {
        lambda_class.set_protection_domain(Some(pd))?;
    }
    if let Some(signers) = caller.signers()? {
        lambda_class.set_signers(Some(signers))?;
    }
    lambda_class.set_module_name(caller.module_name()?)?;
    lambda_class.set_dynamic_nest_host(host)?;

    if let Err(err) = thread.initialize_class(&lambda_class).await {
        return Err(wrap_lambda_define_error(thread, err).await);
    }
    if let Err(err) = thread.register_class(lambda_class.clone()).await {
        return Err(wrap_lambda_define_error(thread, err).await);
    }

    let constructor = lambda_class.try_get_method(CONSTRUCTOR_NAME, &ctor_desc)?;
    if cap_types.is_empty() {
        let obj =
            match GcObject::try_new_instance_async(vm.garbage_collector(), &lambda_class).await {
                Ok(obj) => obj,
                Err(err) => return Err(wrap_lambda_init_error(thread, err.into()).await),
            };
        let singleton = Value::Object(Some(obj));
        if let Err(err) = thread
            .execute(
                &lambda_class,
                &constructor,
                std::slice::from_ref(&singleton),
            )
            .await
        {
            return Err(wrap_lambda_init_error(thread, err).await);
        }
        Ok(Some(ResolvedCallSite::LambdaConstant(singleton)))
    } else {
        Ok(Some(ResolvedCallSite::LambdaConstruct {
            lambda_class,
            constructor,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::{JavaString, Version};

    fn obj_type(name: &str) -> FieldType {
        FieldType::Object(JavaString::from(name))
    }

    #[test]
    fn type_helpers_cover_primitives_wrappers_and_widening() {
        assert_eq!(
            field_type_class_name(&obj_type("java/lang/String")).as_deref(),
            Some("java/lang/String")
        );
        assert_eq!(
            field_type_class_name(&FieldType::Array(Box::new(FieldType::Base(BaseType::Int))))
                .as_deref(),
            Some("[I")
        );
        assert_eq!(field_type_class_name(&FieldType::Base(BaseType::Int)), None);

        assert_eq!(slot_width(&FieldType::Base(BaseType::Long)), 2);
        assert_eq!(slot_width(&FieldType::Base(BaseType::Double)), 2);
        assert_eq!(slot_width(&FieldType::Base(BaseType::Int)), 1);
        assert_eq!(slot_width(&obj_type("java/lang/Object")), 1);

        let all_wrappers = [
            ("java/lang/Boolean", BaseType::Boolean),
            ("java/lang/Byte", BaseType::Byte),
            ("java/lang/Character", BaseType::Char),
            ("java/lang/Short", BaseType::Short),
            ("java/lang/Integer", BaseType::Int),
            ("java/lang/Long", BaseType::Long),
            ("java/lang/Float", BaseType::Float),
            ("java/lang/Double", BaseType::Double),
        ];
        for (name, prim) in all_wrappers {
            assert_eq!(wrapper_primitive(&obj_type(name)), Some(prim));
            assert_eq!(wrapper_class_name(prim), name);
            assert!(is_primitive_widening(prim, prim));
        }
        assert_eq!(wrapper_primitive(&obj_type("java/lang/String")), None);
        assert_eq!(wrapper_primitive(&FieldType::Base(BaseType::Int)), None);

        assert!(is_primitive_widening(BaseType::Byte, BaseType::Short));
        assert!(is_primitive_widening(BaseType::Short, BaseType::Int));
        assert!(is_primitive_widening(BaseType::Char, BaseType::Double));
        assert!(is_primitive_widening(BaseType::Int, BaseType::Long));
        assert!(is_primitive_widening(BaseType::Long, BaseType::Float));
        assert!(is_primitive_widening(BaseType::Float, BaseType::Double));
        assert!(!is_primitive_widening(BaseType::Double, BaseType::Int));
        assert!(!is_primitive_widening(BaseType::Boolean, BaseType::Int));
    }

    #[test]
    fn code_emitter_loads_widens_boxes_unboxes_and_converts() -> Result<()> {
        let mut emitter = CodeEmitter::new();
        let load_types = [
            FieldType::Base(BaseType::Int),
            FieldType::Base(BaseType::Long),
            FieldType::Base(BaseType::Float),
            FieldType::Base(BaseType::Double),
            obj_type("java/lang/Object"),
        ];
        for ft in &load_types {
            for slot in [0u16, 1, 2, 3, 4, 300] {
                emitter.emit_load(ft, slot);
            }
        }
        assert_eq!(emitter.code.len(), 30);

        // All widening pairs + no-op sub-int conversion.
        emitter.emit_widen(BaseType::Byte, BaseType::Int);
        emitter.emit_widen(BaseType::Int, BaseType::Long);
        emitter.emit_widen(BaseType::Int, BaseType::Float);
        emitter.emit_widen(BaseType::Int, BaseType::Double);
        emitter.emit_widen(BaseType::Long, BaseType::Float);
        emitter.emit_widen(BaseType::Long, BaseType::Double);
        emitter.emit_widen(BaseType::Float, BaseType::Double);
        emitter.emit_widen(BaseType::Double, BaseType::Int);

        let mut pool = ConstantPool::default();
        for prim in [
            BaseType::Boolean,
            BaseType::Byte,
            BaseType::Char,
            BaseType::Short,
            BaseType::Int,
            BaseType::Long,
            BaseType::Float,
            BaseType::Double,
        ] {
            emitter.emit_box(&mut pool, prim)?;
            emitter.emit_unbox(&mut pool, prim)?;
        }

        // Convert-type paths: identity, prim->prim, prim->wrapper, prim->interface,
        // wrapper->prim (char/boolean + numeric), Object->prim (char/boolean/number),
        // and ref->ref with functional + target casts.
        let int_t = FieldType::Base(BaseType::Int);
        let long_t = FieldType::Base(BaseType::Long);
        let char_t = FieldType::Base(BaseType::Char);
        let bool_t = FieldType::Base(BaseType::Boolean);
        let obj_t = obj_type("java/lang/Object");
        let str_t = obj_type("java/lang/String");
        let num_t = obj_type("java/lang/Number");
        let long_w = obj_type("java/lang/Long");
        let char_w = obj_type("java/lang/Character");
        let bool_w = obj_type("java/lang/Boolean");

        emitter.emit_convert_type(&mut pool, &int_t, &int_t, &int_t)?;
        emitter.emit_convert_type(&mut pool, &int_t, &long_t, &int_t)?;
        emitter.emit_convert_type(&mut pool, &int_t, &long_w, &int_t)?;
        emitter.emit_convert_type(&mut pool, &int_t, &num_t, &int_t)?;
        emitter.emit_convert_type(&mut pool, &int_t, &obj_t, &int_t)?;
        emitter.emit_convert_type(&mut pool, &obj_t, &long_t, &char_w)?;
        emitter.emit_convert_type(&mut pool, &bool_w, &bool_t, &bool_w)?;
        emitter.emit_convert_type(&mut pool, &long_w, &long_t, &long_w)?;
        emitter.emit_convert_type(&mut pool, &obj_t, &char_t, &obj_t)?;
        emitter.emit_convert_type(&mut pool, &obj_t, &bool_t, &obj_t)?;
        emitter.emit_convert_type(&mut pool, &obj_t, &int_t, &obj_t)?;
        emitter.emit_convert_type(&mut pool, &obj_t, &str_t, &obj_t)?;
        emitter.emit_convert_type(&mut pool, &obj_t, &num_t, &long_w)?;
        assert!(emitter.max_stack_u16().is_some());
        Ok(())
    }

    #[test]
    fn emit_convert_type_matches_openjdk_functional_type_semantics() -> Result<()> {
        let int_t = FieldType::Base(BaseType::Int);
        let long_t = FieldType::Base(BaseType::Long);
        let char_t = FieldType::Base(BaseType::Char);
        let obj_t = obj_type("java/lang/Object");

        // 1. OpenJDK `InnerClassLambdaMetafactory` calls `convertType(implRet, samRet, samRet)`:
        //    for `mr=Object, sr=Object` (even when `inst_ret=String`), no `checkcast` is emitted.
        let spec = make_base_spec(
            ReferenceKind::InvokeStatic,
            "()Ljava/lang/Object;",
            &[],
            &[],
            Some(&obj_t),
            &[],
            Some(&obj_t),
        );
        let (cf, _) = build_lambda_class_file(&spec)?.expect("lambda class built");
        let sam_method = cf.methods.get(1).expect("SAM forwarding method");
        let Some(Attribute::Code { code, .. }) = sam_method.attributes.first() else {
            panic!("expected Code attribute");
        };
        assert!(
            !code
                .iter()
                .any(|ins| matches!(ins, Instruction::Checkcast(_))),
            "OpenJDK InnerClassLambdaMetafactory emits no checkcast for Object -> Object return"
        );

        // 2. OpenJDK `TypeConvertingMethodAdapter`: `arg=Object, target=int, functional=char`
        //    treats primitive `functional` as `src = arg` -> `checkcast Number` + `Number.intValue`.
        let mut pool = ConstantPool::default();
        let mut e2 = CodeEmitter::new();
        e2.emit_convert_type(&mut pool, &obj_t, &int_t, &char_t)?;
        assert_eq!(e2.code.len(), 2);
        let Some(&Instruction::Checkcast(cast_idx)) = e2.code.first() else {
            panic!("expected checkcast, got {:?}", e2.code);
        };
        assert_eq!(
            pool.try_get_class(cast_idx)?.to_str_lossy(),
            "java/lang/Number"
        );
        let Some(&Instruction::Invokevirtual(unbox_idx)) = e2.code.get(1) else {
            panic!("expected invokevirtual, got {:?}", e2.code);
        };
        let Constant::MethodRef {
            class_index,
            name_and_type_index,
        } = pool.try_get(unbox_idx)?
        else {
            panic!("expected MethodRef");
        };
        assert_eq!(
            pool.try_get_class(*class_index)?.to_str_lossy(),
            "java/lang/Number"
        );
        let (name_idx, desc_idx) = pool.try_get_name_and_type(*name_and_type_index)?;
        assert_eq!(pool.try_get_utf8(*name_idx)?.to_str_lossy(), "intValue");
        assert_eq!(pool.try_get_utf8(*desc_idx)?.to_str_lossy(), "()I");

        // 3. OpenJDK `TypeConvertingMethodAdapter`: `arg=int, target=Object, functional=long`
        //    inspects only `target` (not `functional`), boxing `Integer.valueOf(I)` without `i2l`.
        let mut pool3 = ConstantPool::default();
        let mut e3 = CodeEmitter::new();
        e3.emit_convert_type(&mut pool3, &int_t, &obj_t, &long_t)?;
        assert_eq!(e3.code.len(), 1);
        let Some(&Instruction::Invokestatic(box_idx)) = e3.code.first() else {
            panic!("expected invokestatic Integer.valueOf, got {:?}", e3.code);
        };
        let Constant::MethodRef {
            class_index,
            name_and_type_index,
        } = pool3.try_get(box_idx)?
        else {
            panic!("expected MethodRef");
        };
        assert_eq!(
            pool3.try_get_class(*class_index)?.to_str_lossy(),
            "java/lang/Integer"
        );
        let (name_idx, desc_idx) = pool3.try_get_name_and_type(*name_and_type_index)?;
        assert_eq!(pool3.try_get_utf8(*name_idx)?.to_str_lossy(), "valueOf");
        assert_eq!(
            pool3.try_get_utf8(*desc_idx)?.to_str_lossy(),
            "(I)Ljava/lang/Integer;"
        );
        Ok(())
    }

    fn make_base_spec<'a>(
        impl_kind: ReferenceKind,
        sam_desc: &'a str,
        cap_types: &'a [FieldType],
        sam_params: &'a [FieldType],
        sam_ret: Option<&'a FieldType>,
        impl_effective_params: &'a [FieldType],
        impl_effective_ret: Option<&'a FieldType>,
    ) -> LambdaSpec<'a> {
        LambdaSpec {
            version: Version::Java21 { minor: 0 },
            caller_name: "TestCaller",
            caller_is_interface: false,
            code_source_url: None,
            interface_name: "TestSam",
            sam_name: "apply",
            sam_desc,
            cap_types,
            sam_params,
            sam_ret,
            inst_params: sam_params,
            impl_kind,
            impl_owner_name: "TestTarget",
            impl_owner_is_interface: false,
            impl_name: if impl_kind == ReferenceKind::NewInvokeSpecial {
                CONSTRUCTOR_NAME
            } else {
                "target"
            },
            impl_desc: "()V",
            impl_effective_params,
            impl_effective_ret,
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn assert_lambda_builds(
        kind: ReferenceKind,
        caller_iface: bool,
        owner_iface: bool,
        sam_desc: &str,
        caps: &[FieldType],
        sam_params: &[FieldType],
        sam_ret: Option<&FieldType>,
        impl_ret: Option<&FieldType>,
    ) -> Result<()> {
        let mut eff_params = caps.to_vec();
        eff_params.extend_from_slice(sam_params);
        let mut spec = make_base_spec(
            kind,
            sam_desc,
            caps,
            sam_params,
            sam_ret,
            &eff_params,
            impl_ret,
        );
        spec.caller_is_interface = caller_iface;
        spec.impl_owner_is_interface = owner_iface;
        assert!(
            build_lambda_class_file(&spec)?.is_some(),
            "expected built classfile for {kind:?}"
        );
        Ok(())
    }

    #[test]
    fn build_lambda_class_file_covers_all_invoke_kinds_and_returns() -> Result<()> {
        let int_t = FieldType::Base(BaseType::Int);
        let long_t = FieldType::Base(BaseType::Long);
        let float_t = FieldType::Base(BaseType::Float);
        let double_t = FieldType::Base(BaseType::Double);
        let str_t = obj_type("java/lang/String");

        assert_lambda_builds(
            ReferenceKind::InvokeStatic,
            false,
            true,
            "()V",
            &[],
            &[],
            None,
            Some(&long_t),
        )?;
        assert_lambda_builds(
            ReferenceKind::InvokeStatic,
            false,
            false,
            "(I)I",
            std::slice::from_ref(&int_t),
            std::slice::from_ref(&int_t),
            Some(&int_t),
            Some(&int_t),
        )?;
        assert_lambda_builds(
            ReferenceKind::InvokeVirtual,
            false,
            false,
            "()J",
            std::slice::from_ref(&str_t),
            &[],
            Some(&long_t),
            Some(&long_t),
        )?;
        assert_lambda_builds(
            ReferenceKind::InvokeInterface,
            false,
            true,
            "()F",
            std::slice::from_ref(&str_t),
            &[],
            Some(&float_t),
            Some(&float_t),
        )?;
        assert_lambda_builds(
            ReferenceKind::InvokeSpecial,
            false,
            false,
            "()D",
            std::slice::from_ref(&str_t),
            &[],
            Some(&double_t),
            Some(&double_t),
        )?;
        assert_lambda_builds(
            ReferenceKind::InvokeSpecial,
            true,
            true,
            "()V",
            std::slice::from_ref(&str_t),
            &[],
            None,
            Some(&int_t),
        )?;
        assert_lambda_builds(
            ReferenceKind::NewInvokeSpecial,
            false,
            false,
            "()Ljava/lang/String;",
            &[],
            &[],
            Some(&str_t),
            Some(&str_t),
        )?;
        Ok(())
    }

    #[test]
    fn build_lambda_class_file_rejects_invalid_kind_and_void_impl() -> Result<()> {
        let int_t = FieldType::Base(BaseType::Int);
        let bad_kind = make_base_spec(ReferenceKind::GetField, "()V", &[], &[], None, &[], None);
        assert!(build_lambda_class_file(&bad_kind)?.is_none());
        let void_impl = make_base_spec(
            ReferenceKind::InvokeStatic,
            "()I",
            &[],
            &[],
            Some(&int_t),
            &[],
            None,
        );
        assert!(build_lambda_class_file(&void_impl)?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn parse_bsm_valid_and_rejection_cases() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let caller = thread.class("java/lang/Object").await?;

        let mut pool = ConstantPool::default();
        let lmf_cls = pool.add_class(LAMBDA_METAFACTORY_CLASS)?;
        let lmf_mr =
            pool.add_method_ref(lmf_cls, LAMBDA_METAFACTORY_METHOD, LAMBDA_METAFACTORY_DESC)?;
        let bsm_mh = pool.add_method_handle(ReferenceKind::InvokeStatic, lmf_mr)?;
        let wrong_kind_mh = pool.add_method_handle(ReferenceKind::InvokeVirtual, lmf_mr)?;
        let other_cls = pool.add_class("java/lang/String")?;
        let other_mr = pool.add_method_ref(
            other_cls,
            LAMBDA_METAFACTORY_METHOD,
            LAMBDA_METAFACTORY_DESC,
        )?;
        let other_cls_mh = pool.add_method_handle(ReferenceKind::InvokeStatic, other_mr)?;
        let alt_method_ref =
            pool.add_method_ref(lmf_cls, "altMetafactory", LAMBDA_METAFACTORY_DESC)?;
        let alt_handle = pool.add_method_handle(ReferenceKind::InvokeStatic, alt_method_ref)?;
        let sam_mt = pool.add_method_type("()V")?;
        let value_of_ref = pool.add_method_ref(other_cls, "valueOf", "(I)Ljava/lang/String;")?;
        let value_of_handle = pool.add_method_handle(ReferenceKind::InvokeStatic, value_of_ref)?;
        let field_ref = pool.add_field_ref(
            other_cls,
            "CASE_INSENSITIVE_ORDER",
            "Ljava/util/Comparator;",
        )?;
        let bad_impl_mh = pool.add_method_handle(ReferenceKind::GetField, field_ref)?;

        assert!(
            parse_lambda_bsm(
                &caller,
                &pool,
                &BootstrapMethod {
                    bootstrap_method_ref: bsm_mh,
                    arguments: vec![sam_mt, value_of_handle, sam_mt],
                },
            )
            .is_some()
        );
        for (mh, args) in [
            (bsm_mh, vec![sam_mt]),
            (wrong_kind_mh, vec![sam_mt, value_of_handle, sam_mt]),
            (other_cls_mh, vec![sam_mt, value_of_handle, sam_mt]),
            (alt_handle, vec![sam_mt, value_of_handle, sam_mt]),
            (bsm_mh, vec![value_of_handle, value_of_handle, sam_mt]),
            (bsm_mh, vec![sam_mt, sam_mt, sam_mt]),
            (bsm_mh, vec![sam_mt, value_of_handle, value_of_handle]),
            (bsm_mh, vec![sam_mt, bad_impl_mh, sam_mt]),
        ] {
            assert!(
                parse_lambda_bsm(
                    &caller,
                    &pool,
                    &BootstrapMethod {
                        bootstrap_method_ref: mh,
                        arguments: args,
                    },
                )
                .is_none()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn adaptability_and_captured_arg_checks() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let caller = thread.class("java/lang/Object").await?;
        let mut classes = AHashMap::new();
        let obj_t = obj_type("java/lang/Object");
        let str_t = obj_type("java/lang/String");
        let num_t = obj_type("java/lang/Number");
        let int_w = obj_type("java/lang/Integer");
        let bool_w = obj_type("java/lang/Boolean");
        let char_w = obj_type("java/lang/Character");
        for ft in [&obj_t, &str_t, &num_t, &int_w, &bool_w, &char_w] {
            assert!(ensure_type_class_resolved(&thread, &caller, ft, &mut classes).await?);
        }
        assert!(
            ensure_type_class_resolved(
                &thread,
                &caller,
                &FieldType::Base(BaseType::Int),
                &mut classes,
            )
            .await?
        );
        assert!(ensure_type_class_resolved(&thread, &caller, &obj_t, &mut classes).await?);
        assert!(
            !ensure_type_class_resolved(
                &thread,
                &caller,
                &obj_type("com/nonexistent/NoSuchLambdaType"),
                &mut classes,
            )
            .await?
        );

        let int_t = FieldType::Base(BaseType::Int);
        let long_t = FieldType::Base(BaseType::Long);
        let bool_t = FieldType::Base(BaseType::Boolean);
        let char_t = FieldType::Base(BaseType::Char);

        assert!(is_adaptable_to(&thread, &classes, &int_t, &long_t, true).await?);
        assert!(is_adaptable_to(&thread, &classes, &int_t, &num_t, true).await?);
        assert!(!is_adaptable_to(&thread, &classes, &int_t, &str_t, true).await?);
        // OpenJDK checks wrapper unboxing+widening BEFORE `if (strict) return false;`.
        assert!(is_adaptable_to(&thread, &classes, &int_w, &int_t, true).await?);
        assert!(is_adaptable_to(&thread, &classes, &int_w, &long_t, true).await?);
        assert!(!is_adaptable_to(&thread, &classes, &obj_t, &int_t, true).await?);
        assert!(!is_adaptable_to(&thread, &classes, &num_t, &int_t, true).await?);
        assert!(is_adaptable_to(&thread, &classes, &int_w, &long_t, false).await?);
        assert!(is_adaptable_to(&thread, &classes, &obj_t, &bool_t, false).await?);
        assert!(is_adaptable_to(&thread, &classes, &obj_t, &char_t, false).await?);
        assert!(is_adaptable_to(&thread, &classes, &num_t, &int_t, false).await?);
        assert!(!is_adaptable_to(&thread, &classes, &str_t, &int_t, false).await?);
        assert!(is_adaptable_to(&thread, &classes, &obj_t, &str_t, false).await?);
        assert!(is_adaptable_to(&thread, &classes, &str_t, &obj_t, true).await?);
        assert!(!is_adaptable_to(&thread, &classes, &obj_t, &str_t, true).await?);

        // `Class.isAssignableFrom` for inst -> sam descriptor checks (no primitive widening/boxing).
        assert!(is_assignable_type(&thread, &classes, &int_t, &int_t).await?);
        assert!(!is_assignable_type(&thread, &classes, &int_t, &long_t).await?);
        assert!(!is_assignable_type(&thread, &classes, &int_t, &obj_t).await?);
        assert!(!is_assignable_type(&thread, &classes, &int_w, &int_t).await?);
        assert!(is_assignable_type(&thread, &classes, &str_t, &obj_t).await?);
        assert!(!is_assignable_type(&thread, &classes, &obj_t, &str_t).await?);

        // Captured args: only index 0 of instance methods permits reference subtyping.
        assert!(is_captured_arg_compatible(&thread, &classes, &int_t, &int_t, false).await?);
        assert!(!is_captured_arg_compatible(&thread, &classes, &int_t, &long_t, false).await?);
        assert!(!is_captured_arg_compatible(&thread, &classes, &str_t, &obj_t, false).await?);
        assert!(is_captured_arg_compatible(&thread, &classes, &str_t, &obj_t, true).await?);
        assert!(!is_captured_arg_compatible(&thread, &classes, &obj_t, &str_t, true).await?);
        assert!(!is_captured_arg_compatible(&thread, &classes, &int_t, &obj_t, true).await?);

        // JVMS §4.2.2 unqualified method name validation.
        assert!(is_valid_sam_name("run"));
        assert!(!is_valid_sam_name(""));
        for illegal in ["a.b", "a;b", "a[b", "a/b", "<init>", "<clinit>", "a>b"] {
            assert!(
                !is_valid_sam_name(illegal),
                "expected rejection of {illegal}"
            );
        }
        assert!(!startup_lambda_fast_path_disabled(&vm));
        Ok(())
    }

    #[expect(clippy::too_many_arguments)]
    async fn build_caller_with_lambda_indy(
        thread: &Arc<Thread>,
        caller_name: &str,
        sam_name: &str,
        factory_desc: &str,
        sam_desc: &str,
        impl_kind: ReferenceKind,
        impl_owner: &str,
        impl_name: &str,
        impl_desc: &str,
        inst_desc: &str,
    ) -> Result<(Arc<Class>, Arc<ClassFile<'static>>, BootstrapMethod, u16)> {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class(caller_name)?;
        let super_class = pool.add_class("java/lang/Object")?;
        let bsm_cls = pool.add_class(LAMBDA_METAFACTORY_CLASS)?;
        let bsm_ref =
            pool.add_method_ref(bsm_cls, LAMBDA_METAFACTORY_METHOD, LAMBDA_METAFACTORY_DESC)?;
        let bsm_mh = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_ref)?;
        let sam_mt = pool.add_method_type(sam_desc)?;
        let inst_mt = pool.add_method_type(inst_desc)?;
        let impl_cls = pool.add_class(impl_owner)?;
        let impl_ref = if impl_kind == ReferenceKind::InvokeInterface {
            pool.add_interface_method_ref(impl_cls, impl_name, impl_desc)?
        } else {
            pool.add_method_ref(impl_cls, impl_name, impl_desc)?
        };
        let impl_mh = pool.add_method_handle(impl_kind, impl_ref)?;
        let bsm = BootstrapMethod {
            bootstrap_method_ref: bsm_mh,
            arguments: vec![sam_mt, impl_mh, inst_mt],
        };
        let bsm_attr_name = pool.add_utf8("BootstrapMethods")?;
        let indy_idx = pool.add_invoke_dynamic(0, sam_name, factory_desc)?;
        let code_idx = pool.add_utf8("Code")?;
        let test_name = pool.add_utf8("test")?;
        let test_desc = pool.add_utf8("()V")?;
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: test_name,
            descriptor_index: test_desc,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack: 1,
                max_locals: 0,
                code: vec![Instruction::Return],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        };
        let cf = ClassFile {
            version: Version::Java21 { minor: 0 },
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: pool,
            this_class,
            super_class,
            methods: vec![method],
            attributes: vec![Attribute::BootstrapMethods {
                name_index: bsm_attr_name,
                methods: vec![bsm.clone()],
            }],
            ..Default::default()
        };
        let cf_arc = Arc::new(cf.clone());
        let caller = Class::from(None, cf)?;
        let object = thread.class("java/lang/Object").await?;
        caller.set_parent(Some(object))?;
        thread.register_class(caller.clone()).await?;
        Ok((caller, cf_arc, bsm, indy_idx))
    }

    #[tokio::test]
    async fn caller_sensitive_and_method_handle_subclass_targets_fall_back() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        // 1. `@CallerSensitive` method reference (`MethodHandles::lookup`) must return Ok(None).
        let (caller, cf, bsm, _) = build_caller_with_lambda_indy(
            &thread,
            "LambdaFastCallerSensitiveTest",
            "get",
            "()Ljava/util/function/Supplier;",
            "()Ljava/lang/Object;",
            ReferenceKind::InvokeStatic,
            "java/lang/invoke/MethodHandles",
            "lookup",
            "()Ljava/lang/invoke/MethodHandles$Lookup;",
            "()Ljava/lang/invoke/MethodHandles$Lookup;",
        )
        .await?;
        let fast = try_link_lambda_metafactory(
            &thread,
            &caller,
            &cf,
            &bsm,
            "get",
            "()Ljava/util/function/Supplier;",
        )
        .await?;
        assert!(
            fast.is_none(),
            "@CallerSensitive MethodHandles::lookup must fall back out of lambda_fast"
        );

        // 2. Concrete subclass of `MethodHandle` targeting method declared on `MethodHandle`
        //    must return Ok(None) (not bypass the MethodHandle/VarHandle check).
        let mut sub_pool = ConstantPool::default();
        let sub_this = sub_pool.add_class("LambdaFastSubMethodHandle")?;
        let mh_super = sub_pool.add_class("java/lang/invoke/MethodHandle")?;
        let sub_cls = Class::from(
            None,
            ClassFile {
                version: Version::Java21 { minor: 0 },
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: sub_pool,
                this_class: sub_this,
                super_class: mh_super,
                ..Default::default()
            },
        )?;
        let mh_cls = thread.class("java/lang/invoke/MethodHandle").await?;
        sub_cls.set_parent(Some(mh_cls))?;
        thread.register_class(sub_cls).await?;

        let (caller2, cf2, bsm2, _) = build_caller_with_lambda_indy(
            &thread,
            "LambdaFastSubMhCaller",
            "apply",
            "()Ljava/util/function/Function;",
            "(Ljava/lang/Object;)Ljava/lang/Object;",
            ReferenceKind::InvokeVirtual,
            "LambdaFastSubMethodHandle",
            "type",
            "()Ljava/lang/invoke/MethodType;",
            "(LLambdaFastSubMethodHandle;)Ljava/lang/invoke/MethodType;",
        )
        .await?;
        let fast2 = try_link_lambda_metafactory(
            &thread,
            &caller2,
            &cf2,
            &bsm2,
            "apply",
            "()Ljava/util/function/Function;",
        )
        .await?;
        assert!(
            fast2.is_none(),
            "MethodHandle subclass method declared on MethodHandle must fall back out of lambda_fast"
        );
        Ok(())
    }

    async fn register_noop_target_class(thread: &Arc<Thread>, name: &str) -> Result<()> {
        let mut tgt_pool = ConstantPool::default();
        let tgt_this = tgt_pool.add_class(name)?;
        let tgt_super = tgt_pool.add_class("java/lang/Object")?;
        let tgt_code = tgt_pool.add_utf8("Code")?;
        let tgt_mname = tgt_pool.add_utf8("noop")?;
        let tgt_mdesc = tgt_pool.add_utf8("()V")?;
        let tgt = Class::from(
            None,
            ClassFile {
                version: Version::Java21 { minor: 0 },
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: tgt_pool,
                this_class: tgt_this,
                super_class: tgt_super,
                methods: vec![Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: tgt_mname,
                    descriptor_index: tgt_mdesc,
                    attributes: vec![Attribute::Code {
                        name_index: tgt_code,
                        max_stack: 0,
                        max_locals: 0,
                        code: vec![Instruction::Return],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                }],
                ..Default::default()
            },
        )?;
        tgt.set_parent(Some(thread.class("java/lang/Object").await?))?;
        thread.register_class(tgt).await?;
        Ok(())
    }

    #[tokio::test]
    async fn sealed_functional_interface_falls_back_before_registering() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        // Define a sealed functional interface that only permits `PermittedOnly`.
        let mut iface_pool = ConstantPool::default();
        let iface_this = iface_pool.add_class("LambdaFastSealedIface")?;
        let obj_cls_idx = iface_pool.add_class("java/lang/Object")?;
        let permitted_cls_idx = iface_pool.add_class("PermittedOnly")?;
        let permitted_attr = iface_pool.add_utf8("PermittedSubclasses")?;
        let run_name = iface_pool.add_utf8("run")?;
        let run_desc = iface_pool.add_utf8("()V")?;
        let iface = Class::from(
            None,
            ClassFile {
                version: Version::Java21 { minor: 0 },
                access_flags: ClassAccessFlags::PUBLIC
                    | ClassAccessFlags::INTERFACE
                    | ClassAccessFlags::ABSTRACT,
                constant_pool: iface_pool,
                this_class: iface_this,
                super_class: obj_cls_idx,
                methods: vec![Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
                    name_index: run_name,
                    descriptor_index: run_desc,
                    attributes: Vec::new(),
                }],
                attributes: vec![Attribute::PermittedSubclasses {
                    name_index: permitted_attr,
                    class_indexes: vec![permitted_cls_idx],
                }],
                ..Default::default()
            },
        )?;
        iface.set_parent(Some(thread.class("java/lang/Object").await?))?;
        thread.register_class(iface).await?;
        register_noop_target_class(&thread, "LambdaFastSealedTarget").await?;

        let (caller, cf, bsm, _) = build_caller_with_lambda_indy(
            &thread,
            "LambdaFastSealedCaller",
            "run",
            "()LLambdaFastSealedIface;",
            "()V",
            ReferenceKind::InvokeStatic,
            "LambdaFastSealedTarget",
            "noop",
            "()V",
            "()V",
        )
        .await?;

        // Must fall back cleanly (`Ok(None)`) rather than propagating unwrapped IncompatibleClassChangeError.
        let result = try_link_lambda_metafactory(
            &thread,
            &caller,
            &cf,
            &bsm,
            "run",
            "()LLambdaFastSealedIface;",
        )
        .await?;
        assert!(
            result.is_none(),
            "sealed functional interface must fall back to InnerClassLambdaMetafactory"
        );
        Ok(())
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "builds synthetic default-method interface with failing clinit and verifies two link attempts"
    )]
    async fn failing_default_interface_clinit_wraps_in_internal_error_without_caching_linkage_failure()
    -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        // Functional interface with a default method and a `<clinit>` that throws RuntimeException.
        let mut iface_pool = ConstantPool::default();
        let iface_this = iface_pool.add_class("LambdaFastFailingDefaultIface")?;
        let obj_cls_idx = iface_pool.add_class("java/lang/Object")?;
        let re_cls = iface_pool.add_class("java/lang/RuntimeException")?;
        let re_init = iface_pool.add_method_ref(re_cls, CONSTRUCTOR_NAME, "()V")?;
        let code_idx = iface_pool.add_utf8("Code")?;
        let clinit_name = iface_pool.add_utf8(ristretto_classfile::CLASS_INITIALIZER_NAME)?;
        let void_desc = iface_pool.add_utf8("()V")?;
        let run_name = iface_pool.add_utf8("run")?;
        let def_name = iface_pool.add_utf8("helper")?;
        let iface = Class::from(
            None,
            ClassFile {
                version: Version::Java21 { minor: 0 },
                access_flags: ClassAccessFlags::PUBLIC
                    | ClassAccessFlags::INTERFACE
                    | ClassAccessFlags::ABSTRACT,
                constant_pool: iface_pool,
                this_class: iface_this,
                super_class: obj_cls_idx,
                methods: vec![
                    Method {
                        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
                        name_index: run_name,
                        descriptor_index: void_desc,
                        attributes: Vec::new(),
                    },
                    Method {
                        access_flags: MethodAccessFlags::PUBLIC,
                        name_index: def_name,
                        descriptor_index: void_desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_idx,
                            max_stack: 0,
                            max_locals: 1,
                            code: vec![Instruction::Return],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    },
                    Method {
                        access_flags: MethodAccessFlags::STATIC,
                        name_index: clinit_name,
                        descriptor_index: void_desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_idx,
                            max_stack: 2,
                            max_locals: 0,
                            code: vec![
                                Instruction::New(re_cls),
                                Instruction::Dup,
                                Instruction::Invokespecial(re_init),
                                Instruction::Athrow,
                            ],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    },
                ],
                ..Default::default()
            },
        )?;
        iface.set_parent(Some(thread.class("java/lang/Object").await?))?;
        thread.register_class(iface).await?;
        register_noop_target_class(&thread, "LambdaFastFailingTarget").await?;

        let (caller, cf, _bsm, indy_idx) = build_caller_with_lambda_indy(
            &thread,
            "LambdaFastFailingDefaultCaller",
            "run",
            "()LLambdaFastFailingDefaultIface;",
            "()V",
            ReferenceKind::InvokeStatic,
            "LambdaFastFailingTarget",
            "noop",
            "()V",
            "()V",
        )
        .await?;
        let caller_method = caller.try_get_method("test", "()V")?;

        // First call: InternalError(ExceptionInInitializerError)
        let first_err = crate::instruction::invokedynamic::resolve_call_site_for_class_file(
            &thread,
            &caller,
            &caller_method,
            &cf,
            0,
            indy_idx,
        )
        .await
        .expect_err("first link must fail");
        let crate::Error::Throwable(first_throwable) = first_err else {
            panic!("expected Java Throwable, got {first_err:?}");
        };
        assert_eq!(
            first_throwable.as_object_ref()?.class().name(),
            "java/lang/InternalError"
        );
        let first_cause = first_throwable.as_object_ref()?.value("cause")?;
        assert_eq!(
            first_cause.as_object_ref()?.class().name(),
            "java/lang/ExceptionInInitializerError"
        );

        // Second call on the same call site must NOT have cached a LinkageFailure; it must re-run
        // and produce InternalError(NoClassDefFoundError) matching OpenJDK.
        let second_err = crate::instruction::invokedynamic::resolve_call_site_for_class_file(
            &thread,
            &caller,
            &caller_method,
            &cf,
            0,
            indy_idx,
        )
        .await
        .expect_err("second link must also fail");
        let crate::Error::Throwable(second_throwable) = second_err else {
            panic!("expected Java Throwable, got {second_err:?}");
        };
        assert_eq!(
            second_throwable.as_object_ref()?.class().name(),
            "java/lang/InternalError"
        );
        let second_cause = second_throwable.as_object_ref()?.value("cause")?;
        assert_eq!(
            second_cause.as_object_ref()?.class().name(),
            "java/lang/NoClassDefFoundError"
        );
        Ok(())
    }

    #[tokio::test]
    async fn boot_classpath_and_java_base_patch_module_fall_back() -> Result<()> {
        use crate::{ClassPath, ConfigurationBuilder, ModulePatch, VM, VerifyMode};
        use ristretto_gc::GarbageCollector;

        fn test_builder() -> ConfigurationBuilder {
            let gc = GarbageCollector::with_config(
                ristretto_gc::ConfigurationBuilder::new().threads(1).build(),
            );
            ConfigurationBuilder::new()
                .interpreted(true)
                .add_system_property("java.awt.headless", "true")
                .verify_mode(VerifyMode::None)
                .batch_compilation(false)
                .garbage_collector(gc)
        }

        async fn link_runnable_with_config(
            config: crate::Configuration,
            suffix: &str,
        ) -> Result<Option<ResolvedCallSite>> {
            let vm = VM::new(config).await?;
            let thread = vm.primordial_thread().await?;
            let target_name = format!("LambdaFastOverrideTarget{suffix}");
            let caller_name = format!("LambdaFastOverrideCaller{suffix}");
            register_noop_target_class(&thread, &target_name).await?;
            let (caller, cf, bsm, _) = build_caller_with_lambda_indy(
                &thread,
                &caller_name,
                "run",
                "()Ljava/lang/Runnable;",
                "()V",
                ReferenceKind::InvokeStatic,
                &target_name,
                "noop",
                "()V",
                "()V",
            )
            .await?;
            try_link_lambda_metafactory(
                &thread,
                &caller,
                &cf,
                &bsm,
                "run",
                "()Ljava/lang/Runnable;",
            )
            .await
        }

        // 1. Non-`java.base` patch module must still allow the lambda fast path (control check).
        let other_patch_cfg = test_builder()
            .add_patch(ModulePatch::new("java.logging", "."))
            .build()?;
        assert!(
            link_runnable_with_config(other_patch_cfg, "OtherPatch")
                .await?
                .is_some(),
            "patching an unrelated module should still allow the lambda fast path"
        );

        // 2. Non-empty `bootstrap_class_path` may override `java.lang.invoke.LambdaMetafactory`,
        //    so `try_link_lambda_metafactory` must return `Ok(None)`.
        let boot_cp_cfg = test_builder()
            .bootstrap_class_path(ClassPath::from(&["."]))
            .build()?;
        assert!(
            link_runnable_with_config(boot_cp_cfg, "BootCp")
                .await?
                .is_none(),
            "bootstrap_class_path must disable the native lambda fast path"
        );

        // 3. `--patch-module java.base=...` may override `java.lang.invoke.LambdaMetafactory`,
        //    so `try_link_lambda_metafactory` must return `Ok(None)`.
        let base_patch_cfg = test_builder()
            .add_patch(ModulePatch::new("java.base", "."))
            .build()?;
        assert!(
            link_runnable_with_config(base_patch_cfg, "BasePatch")
                .await?
                .is_none(),
            "--patch-module java.base must disable the native lambda fast path"
        );

        Ok(())
    }

    #[test]
    fn build_lambda_class_file_enforces_jvms_255_parameter_slot_limit() -> Result<()> {
        let int_t = FieldType::Base(BaseType::Int);
        let long_t = FieldType::Base(BaseType::Long);
        let check = |sam_desc: &str,
                     caps: &[FieldType],
                     sam_params: &[FieldType],
                     expect_some: bool,
                     msg: &str|
         -> Result<()> {
            let mut eff = caps.to_vec();
            eff.extend_from_slice(sam_params);
            let spec = make_base_spec(
                ReferenceKind::InvokeStatic,
                sam_desc,
                caps,
                sam_params,
                None,
                &eff,
                None,
            );
            let built = build_lambda_class_file(&spec)?;
            if expect_some {
                let (cf, _) = built.expect(msg);
                assert!(
                    cf.verify().is_ok(),
                    "{msg}: generated classfile must verify"
                );
            } else {
                assert!(built.is_none(), "{msg}");
            }
            Ok(())
        };

        // 1. Captured constructor `<init>` takes `this` (1 slot) + captured params (max 255 total).
        check(
            "()V",
            &vec![int_t.clone(); 254],
            &[],
            true,
            "254 int captures (255 total slots) must build",
        )?;
        check(
            "()V",
            &vec![int_t.clone(); 255],
            &[],
            false,
            "255 int captures (256 total slots including this) must fall back",
        )?;
        check(
            "()V",
            &vec![long_t.clone(); 127],
            &[],
            true,
            "127 long captures (255 total slots) must build",
        )?;
        let mut caps_127_long_1_int = vec![long_t.clone(); 127];
        caps_127_long_1_int.push(int_t.clone());
        check(
            "()V",
            &caps_127_long_1_int,
            &[],
            false,
            "127 long + 1 int captures (256 total slots including this) must fall back",
        )?;

        // 2. SAM forwarding instance method takes `this` (1 slot) + SAM params (max 255 total).
        let sam_desc_254 = format!("({})V", "I".repeat(254));
        check(
            &sam_desc_254,
            &[],
            &vec![int_t.clone(); 254],
            true,
            "254 int SAM params (255 total slots) must build",
        )?;
        let sam_desc_255 = format!("({})V", "I".repeat(255));
        check(
            &sam_desc_255,
            &[],
            &vec![int_t.clone(); 255],
            false,
            "255 int SAM params (256 total slots including this) must fall back",
        )?;
        let sam_desc_127_long_1_int = format!("({}I)V", "J".repeat(127));
        let mut sam_127_long_1_int = vec![long_t; 127];
        sam_127_long_1_int.push(int_t);
        check(
            &sam_desc_127_long_1_int,
            &[],
            &sam_127_long_1_int,
            false,
            "127 long + 1 int SAM params (256 total slots including this) must fall back",
        )?;
        Ok(())
    }

    #[expect(clippy::too_many_arguments)]
    async fn build_caller_with_nest_host_and_lambda_indy(
        thread: &Arc<Thread>,
        caller_name: &str,
        nest_host_name: Option<&str>,
        sam_name: &str,
        factory_desc: &str,
        sam_desc: &str,
        impl_kind: ReferenceKind,
        impl_owner: &str,
        impl_name: &str,
        impl_desc: &str,
        inst_desc: &str,
    ) -> Result<(Arc<Class>, Arc<ClassFile<'static>>, BootstrapMethod, u16)> {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class(caller_name)?;
        let super_class = pool.add_class("java/lang/Object")?;
        let bsm_cls = pool.add_class(LAMBDA_METAFACTORY_CLASS)?;
        let bsm_ref =
            pool.add_method_ref(bsm_cls, LAMBDA_METAFACTORY_METHOD, LAMBDA_METAFACTORY_DESC)?;
        let bsm_mh = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_ref)?;
        let sam_mt = pool.add_method_type(sam_desc)?;
        let inst_mt = pool.add_method_type(inst_desc)?;
        let impl_cls = pool.add_class(impl_owner)?;
        let impl_ref = if impl_kind == ReferenceKind::InvokeInterface {
            pool.add_interface_method_ref(impl_cls, impl_name, impl_desc)?
        } else {
            pool.add_method_ref(impl_cls, impl_name, impl_desc)?
        };
        let impl_mh = pool.add_method_handle(impl_kind, impl_ref)?;
        let bsm = BootstrapMethod {
            bootstrap_method_ref: bsm_mh,
            arguments: vec![sam_mt, impl_mh, inst_mt],
        };
        let bsm_attr_name = pool.add_utf8("BootstrapMethods")?;
        let indy_idx = pool.add_invoke_dynamic(0, sam_name, factory_desc)?;
        let code_idx = pool.add_utf8("Code")?;
        let test_name = pool.add_utf8("test")?;
        let test_desc = pool.add_utf8("()V")?;
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: test_name,
            descriptor_index: test_desc,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack: 1,
                max_locals: 0,
                code: vec![Instruction::Return],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        };
        let mut attributes = vec![Attribute::BootstrapMethods {
            name_index: bsm_attr_name,
            methods: vec![bsm.clone()],
        }];
        if let Some(host_name) = nest_host_name {
            let nest_host_attr = pool.add_utf8("NestHost")?;
            let host_class_index = pool.add_class(host_name)?;
            attributes.push(Attribute::NestHost {
                name_index: nest_host_attr,
                host_class_index,
            });
        }
        let cf = ClassFile {
            version: Version::Java21 { minor: 0 },
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: pool,
            this_class,
            super_class,
            methods: vec![method],
            attributes,
            ..Default::default()
        };
        let cls = Class::from(None, cf.clone())?;
        cls.set_parent(Some(thread.class("java/lang/Object").await?))?;
        thread.register_class(cls.clone()).await?;
        Ok((cls, Arc::new(cf), bsm, indy_idx))
    }

    #[tokio::test]
    async fn invalid_or_missing_caller_nest_host_falls_back_without_caching_linkage_failure()
    -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        register_noop_target_class(&thread, "LambdaFastNestHostTarget").await?;

        // 1. Caller with invalid `NestHost` (java/lang/Object does not list caller in NestMembers):
        //    `try_link_lambda_metafactory` must return `Ok(None)` instead of raw IllegalAccessError,
        //    and full resolution must wrap in `InternalError` without caching a `LinkageFailure`.
        let (invalid_caller, invalid_cf, invalid_bsm, invalid_indy_idx) =
            build_caller_with_nest_host_and_lambda_indy(
                &thread,
                "LambdaFastInvalidNestHostCaller",
                Some("java/lang/Object"),
                "run",
                "()Ljava/lang/Runnable;",
                "()V",
                ReferenceKind::InvokeStatic,
                "LambdaFastNestHostTarget",
                "noop",
                "()V",
                "()V",
            )
            .await?;

        let fast = try_link_lambda_metafactory(
            &thread,
            &invalid_caller,
            &invalid_cf,
            &invalid_bsm,
            "run",
            "()Ljava/lang/Runnable;",
        )
        .await?;
        assert!(
            fast.is_none(),
            "invalid caller NestHost must fall back out of lambda_fast instead of returning raw IllegalAccessError"
        );

        let caller_method = invalid_caller.try_get_method("test", "()V")?;
        for attempt in 1..=2 {
            let err = crate::instruction::invokedynamic::resolve_call_site_for_class_file(
                &thread,
                &invalid_caller,
                &caller_method,
                &invalid_cf,
                0,
                invalid_indy_idx,
            )
            .await
            .expect_err("invalid NestHost link must fail");
            let crate::Error::Throwable(throwable) = err else {
                panic!("attempt {attempt}: expected Java Throwable, got {err:?}");
            };
            assert_eq!(
                throwable.as_object_ref()?.class().name(),
                "java/lang/InternalError",
                "attempt {attempt}: OpenJDK wraps defineHiddenClass NESTMATE failure in InternalError"
            );
        }

        // 2. Caller with missing `NestHost` class:
        //    `try_link_lambda_metafactory` must return `Ok(None)` instead of raw ClassNotFound.
        let (missing_caller, missing_cf, missing_bsm, missing_indy_idx) =
            build_caller_with_nest_host_and_lambda_indy(
                &thread,
                "LambdaFastMissingNestHostCaller",
                Some("MissingLambdaNestHost"),
                "run",
                "()Ljava/lang/Runnable;",
                "()V",
                ReferenceKind::InvokeStatic,
                "LambdaFastNestHostTarget",
                "noop",
                "()V",
                "()V",
            )
            .await?;

        let fast_missing = try_link_lambda_metafactory(
            &thread,
            &missing_caller,
            &missing_cf,
            &missing_bsm,
            "run",
            "()Ljava/lang/Runnable;",
        )
        .await?;
        assert!(
            fast_missing.is_none(),
            "missing caller NestHost must fall back out of lambda_fast instead of returning raw ClassNotFound"
        );

        let missing_method = missing_caller.try_get_method("test", "()V")?;
        let missing_err = crate::instruction::invokedynamic::resolve_call_site_for_class_file(
            &thread,
            &missing_caller,
            &missing_method,
            &missing_cf,
            0,
            missing_indy_idx,
        )
        .await
        .expect_err("missing NestHost link must fail");
        let crate::Error::Throwable(missing_throwable) = missing_err else {
            panic!("expected Java Throwable, got {missing_err:?}");
        };
        assert_eq!(
            missing_throwable.as_object_ref()?.class().name(),
            "java/lang/InternalError",
            "missing caller NestHost must wrap in InternalError via standard LambdaMetafactory"
        );
        Ok(())
    }

    #[tokio::test]
    async fn cross_class_private_target_with_broken_nest_host_falls_back() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        for (target_name, caller_name, nest_host) in [
            (
                "LambdaFastBrokenPrivateTarget",
                "LambdaFastBrokenPrivateCaller",
                "java/lang/Object",
            ),
            (
                "LambdaFastMissingPrivateTarget",
                "LambdaFastMissingPrivateCaller",
                "MissingTargetNestHost",
            ),
        ] {
            let mut tgt_pool = ConstantPool::default();
            let tgt_this = tgt_pool.add_class(target_name)?;
            let tgt_super = tgt_pool.add_class("java/lang/Object")?;
            let tgt_code = tgt_pool.add_utf8("Code")?;
            let tgt_mname = tgt_pool.add_utf8("secret")?;
            let tgt_mdesc = tgt_pool.add_utf8("()V")?;
            let nest_host_attr = tgt_pool.add_utf8("NestHost")?;
            let host_idx = tgt_pool.add_class(nest_host)?;
            let tgt = Class::from(
                None,
                ClassFile {
                    version: Version::Java21 { minor: 0 },
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    constant_pool: tgt_pool,
                    this_class: tgt_this,
                    super_class: tgt_super,
                    methods: vec![Method {
                        access_flags: MethodAccessFlags::PRIVATE | MethodAccessFlags::STATIC,
                        name_index: tgt_mname,
                        descriptor_index: tgt_mdesc,
                        attributes: vec![Attribute::Code {
                            name_index: tgt_code,
                            max_stack: 0,
                            max_locals: 0,
                            code: vec![Instruction::Return],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    }],
                    attributes: vec![Attribute::NestHost {
                        name_index: nest_host_attr,
                        host_class_index: host_idx,
                    }],
                    ..Default::default()
                },
            )?;
            tgt.set_parent(Some(thread.class("java/lang/Object").await?))?;
            thread.register_class(tgt).await?;

            let (caller, cf, bsm, _) = build_caller_with_lambda_indy(
                &thread,
                caller_name,
                "run",
                "()Ljava/lang/Runnable;",
                "()V",
                ReferenceKind::InvokeStatic,
                target_name,
                "secret",
                "()V",
                "()V",
            )
            .await?;

            let fast = try_link_lambda_metafactory(
                &thread,
                &caller,
                &cf,
                &bsm,
                "run",
                "()Ljava/lang/Runnable;",
            )
            .await?;
            assert!(
                fast.is_none(),
                "check_method_access nest_host error for {target_name} must fall back (`Ok(None)`) instead of propagating raw error"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn control_flow_errors_propagate_through_lambda_wrappers() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        let cases: [fn() -> crate::Error; 4] = [
            || crate::Error::Exit(17),
            || crate::Error::ContinuationYield,
            || crate::Error::ContinuationPreempt {
                advance_void_call: true,
            },
            || crate::Error::ContinuationPreempt {
                advance_void_call: false,
            },
        ];
        for make_err in cases {
            let expected = make_err();
            assert!(is_control_flow_error(&expected));
            match (
                &expected,
                wrap_lambda_define_error(&thread, make_err()).await,
            ) {
                (crate::Error::Exit(exp), crate::Error::Exit(act)) => {
                    assert_eq!(*exp, act);
                }
                (crate::Error::ContinuationYield, crate::Error::ContinuationYield) => {}
                (
                    crate::Error::ContinuationPreempt {
                        advance_void_call: exp,
                    },
                    crate::Error::ContinuationPreempt {
                        advance_void_call: act,
                    },
                ) => assert_eq!(*exp, act),
                (_, got) => panic!(
                    "wrap_lambda_define_error must propagate control-flow error unchanged, got {got:?}"
                ),
            }
            match (&expected, wrap_lambda_init_error(&thread, make_err()).await) {
                (crate::Error::Exit(exp), crate::Error::Exit(act)) => {
                    assert_eq!(*exp, act);
                }
                (crate::Error::ContinuationYield, crate::Error::ContinuationYield) => {}
                (
                    crate::Error::ContinuationPreempt {
                        advance_void_call: exp,
                    },
                    crate::Error::ContinuationPreempt {
                        advance_void_call: act,
                    },
                ) => assert_eq!(*exp, act),
                (_, got) => panic!(
                    "wrap_lambda_init_error must propagate control-flow error unchanged, got {got:?}"
                ),
            }
        }
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    fn build_exiting_default_interface(iface_name: &str, exit_code: i8) -> Result<Arc<Class>> {
        let mut ipool = ConstantPool::default();
        let ithis = ipool.add_class(iface_name)?;
        let isuper = ipool.add_class("java/lang/Object")?;
        let icode = ipool.add_utf8("Code")?;
        let clinit_name = ipool.add_utf8(ristretto_classfile::CLASS_INITIALIZER_NAME)?;
        let void_desc = ipool.add_utf8("()V")?;
        let sam_name = ipool.add_utf8("run")?;
        let def_name = ipool.add_utf8("def")?;
        let sys_cls = ipool.add_class("java/lang/System")?;
        let sys_exit = ipool.add_method_ref(sys_cls, "exit", "(I)V")?;

        Ok(Class::from(
            None,
            ClassFile {
                version: Version::Java21 { minor: 0 },
                access_flags: ClassAccessFlags::PUBLIC
                    | ClassAccessFlags::INTERFACE
                    | ClassAccessFlags::ABSTRACT,
                constant_pool: ipool,
                this_class: ithis,
                super_class: isuper,
                methods: vec![
                    Method {
                        access_flags: MethodAccessFlags::STATIC,
                        name_index: clinit_name,
                        descriptor_index: void_desc,
                        attributes: vec![Attribute::Code {
                            name_index: icode,
                            max_stack: 1,
                            max_locals: 0,
                            code: vec![
                                Instruction::Bipush(exit_code),
                                Instruction::Invokestatic(sys_exit),
                                Instruction::Return,
                            ],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    },
                    Method {
                        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
                        name_index: sam_name,
                        descriptor_index: void_desc,
                        attributes: Vec::new(),
                    },
                    Method {
                        access_flags: MethodAccessFlags::PUBLIC,
                        name_index: def_name,
                        descriptor_index: void_desc,
                        attributes: vec![Attribute::Code {
                            name_index: icode,
                            max_stack: 0,
                            max_locals: 1,
                            code: vec![Instruction::Return],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    },
                ],
                ..Default::default()
            },
        )?)
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn default_method_interface_clinit_exit_propagates_unchanged() -> Result<()> {
        use crate::{ConfigurationBuilder, VM, VerifyMode};
        use ristretto_gc::{ConfigurationBuilder as GcConfigBuilder, GarbageCollector};

        let gc = GarbageCollector::with_config(
            GcConfigBuilder::new()
                .threads(1)
                .allocation_threshold(0)
                .build(),
        );
        let config = ConfigurationBuilder::new()
            .interpreted(true)
            .add_system_property("java.awt.headless", "true")
            .verify_mode(VerifyMode::None)
            .batch_compilation(false)
            .garbage_collector(gc)
            .build()?;
        let vm = VM::new(config).await?;
        let thread = vm.primordial_thread().await?;

        // Functional interface with a default method (so JVMS §5.5 initializes it when the
        // implementing hidden lambda class is initialized) whose `<clinit>` invokes `System.exit(17)`.
        let iface_name = "LambdaFastExitInterface";
        let iface = build_exiting_default_interface(iface_name, 17)?;
        iface.set_parent(Some(thread.class("java/lang/Object").await?))?;
        thread.register_class(iface).await?;

        register_noop_target_class(&thread, "LambdaFastExitTarget").await?;
        let factory_desc = format!("()L{iface_name};");
        let (caller, cf, bsm, _) = build_caller_with_lambda_indy(
            &thread,
            "LambdaFastExitCaller",
            "run",
            &factory_desc,
            "()V",
            ReferenceKind::InvokeStatic,
            "LambdaFastExitTarget",
            "noop",
            "()V",
            "()V",
        )
        .await?;

        let result =
            try_link_lambda_metafactory(&thread, &caller, &cf, &bsm, "run", &factory_desc).await;
        assert!(
            matches!(result, Err(crate::Error::Exit(17))),
            "expected Error::Exit(17) from interface <clinit>, got {result:?}"
        );
        Ok(())
    }
}
