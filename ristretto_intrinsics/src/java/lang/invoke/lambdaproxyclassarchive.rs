use ahash::AHashMap;
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::{Class, GcObject, Value};
use ristretto_gc::sync::RwLock;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

/// Canonical lookup key for archived lambda proxy classes.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct LambdaProxyKey {
    caller: String,
    interface_method_name: String,
    factory_type: String,
    interface_method_type: String,
    implementation_member: String,
    dynamic_method_type: String,
}

/// Per-VM in-memory archive of generated lambda proxy classes.
#[derive(Default)]
pub(crate) struct LambdaProxyArchive {
    entries: RwLock<AHashMap<LambdaProxyKey, GcObject>>,
}

impl LambdaProxyArchive {
    pub(crate) fn for_vm<V: VM>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    /// Returns a deterministic snapshot of archived proxy descriptions for dynamic CDS dumping.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn snapshot_descriptions(&self) -> Vec<String> {
        let guard = self.entries.read();
        let mut lines: Vec<String> = guard
            .keys()
            .map(|k| {
                format!(
                    "@lambda-proxy {} {} {} {} {} {}",
                    k.caller,
                    k.interface_method_name,
                    k.factory_type,
                    k.interface_method_type,
                    k.implementation_member,
                    k.dynamic_method_type
                )
            })
            .collect();
        lines.sort_unstable();
        lines
    }
}

fn describe_class(value: Option<&GcObject>) -> String {
    let Some(obj) = value else {
        return "<null>".to_string();
    };
    obj.as_object_view()
        .ok()
        .and_then(|o| o.value("name").ok())
        .and_then(|v| v.as_string().ok())
        .unwrap_or_else(|| format!("class#{:?}", obj.identity()))
}

fn describe_method_type(value: Option<&GcObject>) -> String {
    let Some(obj) = value else {
        return "<null>".to_string();
    };
    let Ok(view) = obj.as_object_view() else {
        return format!("mt#{:?}", obj.identity());
    };
    if let Ok(desc) = view.value("methodDescriptor")
        && let Ok(s) = desc.as_string()
    {
        return s;
    }
    let rtype = view
        .value("rtype")
        .ok()
        .and_then(|v| match v {
            Value::Object(opt) => Some(Class::convert_to_descriptor(&describe_class(opt.as_ref()))),
            _ => None,
        })
        .unwrap_or_else(|| "V".to_string());
    let mut params = String::new();
    if let Ok(ptypes) = view.value("ptypes")
        && let Ok((_, elements)) = ptypes.as_class_vec_ref()
    {
        for elem in &elements {
            if let Value::Object(opt) = elem {
                params.push_str(&Class::convert_to_descriptor(&describe_class(opt.as_ref())));
            }
        }
    }
    format!("({params}){rtype}")
}

fn describe_member_name(value: Option<&GcObject>) -> String {
    let Some(obj) = value else {
        return "<null>".to_string();
    };
    let Ok(view) = obj.as_object_view() else {
        return format!("mn#{:?}", obj.identity());
    };
    let clazz = view
        .value("clazz")
        .ok()
        .and_then(|v| match v {
            Value::Object(opt) => Some(describe_class(opt.as_ref())),
            _ => None,
        })
        .unwrap_or_else(|| "<null>".to_string());
    let name = view
        .value("name")
        .ok()
        .and_then(|v| v.as_string().ok())
        .unwrap_or_default();
    let flags = view
        .value("flags")
        .ok()
        .and_then(|v| v.as_i32().ok())
        .unwrap_or(0);
    let member_type = view
        .value("type")
        .ok()
        .and_then(|v| match v {
            Value::Object(opt) => opt.as_ref().map(|t| {
                Value::Object(Some(t.clone()))
                    .as_string()
                    .unwrap_or_else(|_| describe_method_type(Some(t)))
            }),
            _ => None,
        })
        .unwrap_or_default();
    format!("{clazz}.{name}:{member_type}#{flags}")
}

fn build_key(
    caller: Option<&GcObject>,
    interface_method_name: Option<&GcObject>,
    factory_type: Option<&GcObject>,
    interface_method_type: Option<&GcObject>,
    implementation_member: Option<&GcObject>,
    dynamic_method_type: Option<&GcObject>,
) -> LambdaProxyKey {
    let method_name = interface_method_name
        .and_then(|s| Value::Object(Some(s.clone())).as_string().ok())
        .unwrap_or_else(|| "<null>".to_string());
    LambdaProxyKey {
        caller: describe_class(caller),
        interface_method_name: method_name,
        factory_type: describe_method_type(factory_type),
        interface_method_type: describe_method_type(interface_method_type),
        implementation_member: describe_member_name(implementation_member),
        dynamic_method_type: describe_method_type(dynamic_method_type),
    }
}

#[intrinsic_method(
    "java/lang/invoke/LambdaProxyClassArchive.addToArchive(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MemberName;Ljava/lang/invoke/MethodType;Ljava/lang/Class;)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn add_to_archive<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let lambda_proxy_class = parameters.pop_reference()?;
    let dynamic_method_type = parameters.pop_reference()?;
    let implementation_member = parameters.pop_reference()?;
    let interface_method_type = parameters.pop_reference()?;
    let factory_type = parameters.pop_reference()?;
    let interface_method_name = parameters.pop_reference()?;
    let caller = parameters.pop_reference()?;

    let Some(proxy_class) = lambda_proxy_class else {
        return Ok(None);
    };
    let key = build_key(
        caller.as_ref(),
        interface_method_name.as_ref(),
        factory_type.as_ref(),
        interface_method_type.as_ref(),
        implementation_member.as_ref(),
        dynamic_method_type.as_ref(),
    );
    let vm = thread.vm()?;
    let archive = LambdaProxyArchive::for_vm(&*vm)?;
    archive.entries.write().insert(key, proxy_class);
    Ok(None)
}

#[intrinsic_method(
    "java/lang/invoke/LambdaProxyClassArchive.findFromArchive(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MemberName;Ljava/lang/invoke/MethodType;)Ljava/lang/Class;",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn find_from_archive<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dynamic_method_type = parameters.pop_reference()?;
    let implementation_member = parameters.pop_reference()?;
    let interface_method_type = parameters.pop_reference()?;
    let factory_type = parameters.pop_reference()?;
    let interface_method_name = parameters.pop_reference()?;
    let caller = parameters.pop_reference()?;

    let key = build_key(
        caller.as_ref(),
        interface_method_name.as_ref(),
        factory_type.as_ref(),
        interface_method_type.as_ref(),
        implementation_member.as_ref(),
        dynamic_method_type.as_ref(),
    );
    let vm = thread.vm()?;
    let archive = LambdaProxyArchive::for_vm(&*vm)?;
    let found = archive.entries.read().get(&key).cloned();
    Ok(Some(Value::Object(found)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::JavaObject;

    #[tokio::test]
    async fn test_add_and_find_archive_round_trip() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let caller_class = thread
            .class("java.lang.Object")
            .await?
            .to_object(&thread)
            .await?;
        let proxy_class = thread
            .class("java.lang.Runnable")
            .await?
            .to_object(&thread)
            .await?;
        let method_name = "run".to_object(&thread).await?;

        // Initially absent
        let missing = find_from_archive(
            thread.clone(),
            Parameters::new(vec![
                caller_class.clone(),
                method_name.clone(),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(missing, Some(Value::Object(None)));

        // Store proxy class
        let added = add_to_archive(
            thread.clone(),
            Parameters::new(vec![
                caller_class.clone(),
                method_name.clone(),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                proxy_class.clone(),
            ]),
        )?;
        assert_eq!(added, None);

        // Retrieve stored proxy class
        let found = find_from_archive(
            thread,
            Parameters::new(vec![
                caller_class,
                method_name,
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(found, Some(proxy_class));
        Ok(())
    }

    #[tokio::test]
    async fn archive_lookup_survives_method_descriptor_caching() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        let method_type = async |descriptor: &str| -> Result<Value> {
            let value = thread.invoke(
                "java/lang/invoke/MethodType",
                "fromMethodDescriptorString(Ljava/lang/String;Ljava/lang/ClassLoader;)Ljava/lang/invoke/MethodType;",
                &[descriptor.to_object(&thread).await?, Value::Object(None)],
            ).await?;
            Ok(value.expect("MethodType"))
        };
        let caller = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let proxy = thread
            .class("java/util/function/BiFunction")
            .await?
            .to_object(&thread)
            .await?;
        let implementation_type = method_type("(II)Ljava/lang/String;").await?;
        let implementation = thread
            .object(
                "java/lang/invoke/MemberName",
                "Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;B",
                &[
                    caller.clone(),
                    "substring".to_object(&thread).await?,
                    implementation_type.clone(),
                    Value::Int(5),
                ],
            )
            .await?;
        let factory = method_type("(Ljava/lang/String;)Ljava/util/function/BiFunction;").await?;
        let erased =
            method_type("(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;").await?;
        let instantiated =
            method_type("(Ljava/lang/Integer;Ljava/lang/Integer;)Ljava/lang/String;").await?;
        let arguments = vec![
            caller,
            "apply".to_object(&thread).await?,
            factory.clone(),
            erased,
            implementation,
            instantiated,
        ];
        let mut registration = arguments.clone();
        registration.push(proxy.clone());
        add_to_archive(thread.clone(), Parameters::new(registration))?;
        for ty in [factory, implementation_type] {
            thread
                .invoke(
                    "java/lang/invoke/MethodType",
                    "toMethodDescriptorString()Ljava/lang/String;",
                    &[ty],
                )
                .await?;
        }
        let found = find_from_archive(thread.clone(), Parameters::new(arguments.clone()))?;
        assert_eq!(found, Some(proxy));
        let mut different = arguments;
        different.pop();
        different.push(
            method_type("(Ljava/lang/Integer;Ljava/lang/Integer;)Ljava/lang/CharSequence;").await?,
        );
        assert_eq!(
            find_from_archive(thread, Parameters::new(different))?,
            Some(Value::Object(None))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_add_null_proxy_is_noop() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = add_to_archive(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }
}
