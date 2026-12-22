use crate::java::lang::class::get_class_no_init;
use crate::java::lang::classloader::define_hidden_nestmate_class;
use crate::jdk::internal::misc::cds::CdsState;
use ahash::AHashMap;
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::{Class, ClassLoaderType, GcObject, Value};
use ristretto_gc::sync::RwLock;
use ristretto_macros::intrinsic_method;
use ristretto_types::{InstrumentationManager, Parameters, Result, Thread, VM};
use std::sync::Arc;

/// Canonical lookup key for archived lambda proxy classes.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
struct LambdaProxyKey {
    caller: String,
    interface_method_name: String,
    factory_type: String,
    interface_method_type: String,
    implementation_member: String,
    dynamic_method_type: String,
}

/// Persisted lambda proxy classfile record stored in an RCDS archive (Section 4).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArchivedLambdaProxy {
    /// Binary name of the caller class (e.g. `java.time.format.DateTimeFormatter`).
    pub caller: String,
    /// Single-abstract-method name.
    pub interface_method_name: String,
    /// Factory method descriptor (captured types -> functional interface).
    pub factory_type: String,
    /// Erased functional interface method descriptor.
    pub interface_method_type: String,
    /// Canonical `MemberName` descriptor (`owner.name:type#flags`).
    pub implementation_member: String,
    /// Instantiated dynamic method descriptor.
    pub dynamic_method_type: String,
    /// 64-bit `ClassFile` checksum of the caller class (`0` for bootstrap callers, which are
    /// fingerprinted by the RCDS `lib/modules` header).
    pub caller_fingerprint: u64,
    /// `true` when the caller class is loaded by the bootstrap class loader.
    pub is_bootstrap_caller: bool,
    /// Raw `.class` bytes produced by `InnerClassLambdaMetafactory.generateInnerClass()`.
    pub class_bytes: Vec<u8>,
}

#[derive(Clone, Debug)]
struct ArchivedLambdaProxyEntry {
    caller_fingerprint: u64,
    is_bootstrap_caller: bool,
    class_bytes: Vec<u8>,
}

/// Per-VM archive of generated lambda proxy classes supporting both in-memory caching and
/// cross-process RCDS persistence via `OpenJDK`'s `LambdaProxyClassArchive` native hooks.
#[derive(Debug, Default)]
pub struct LambdaProxyArchive {
    entries: RwLock<AHashMap<LambdaProxyKey, GcObject>>,
    archived_bytes: RwLock<AHashMap<LambdaProxyKey, ArchivedLambdaProxyEntry>>,
    staged_bytes: RwLock<AHashMap<usize, Vec<u8>>>,
}

impl LambdaProxyArchive {
    /// Returns the per-VM [`LambdaProxyArchive`], initializing it if absent.
    ///
    /// # Errors
    ///
    /// Returns an error if the VM's resource manager cannot initialize the entry.
    pub fn for_vm<V: VM>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    /// Stages raw hidden classfile bytes during `ClassLoader.defineClass0` while CDS dump
    /// recording is active, so the immediately following `LambdaProxyClassArchive.addToArchive`
    /// call can persist the exact bytes produced by `InnerClassLambdaMetafactory`.
    pub fn stage_hidden_class_bytes(&self, class: &Arc<Class>, bytes: Vec<u8>) {
        let key = Arc::as_ptr(class) as usize;
        self.staged_bytes.write().insert(key, bytes);
    }

    /// Seeds archived lambda proxy classfiles decoded from an RCDS archive at VM startup.
    pub fn seed_archived_proxies(&self, proxies: Vec<ArchivedLambdaProxy>) {
        let mut archived = self.archived_bytes.write();
        archived.reserve(proxies.len());
        for proxy in proxies {
            let key = LambdaProxyKey {
                caller: proxy.caller,
                interface_method_name: proxy.interface_method_name,
                factory_type: proxy.factory_type,
                interface_method_type: proxy.interface_method_type,
                implementation_member: proxy.implementation_member,
                dynamic_method_type: proxy.dynamic_method_type,
            };
            archived.insert(
                key,
                ArchivedLambdaProxyEntry {
                    caller_fingerprint: proxy.caller_fingerprint,
                    is_bootstrap_caller: proxy.is_bootstrap_caller,
                    class_bytes: proxy.class_bytes,
                },
            );
        }
    }

    /// Returns a deterministic snapshot of archived lambda proxy classfiles for RCDS dumping.
    ///
    /// When `bootstrap_only` is `true`, only proxies whose caller is loaded by the bootstrap class
    /// loader are included (used when writing the shared default per-JDK RCDS cache).
    #[must_use]
    pub fn snapshot_archived_proxies(&self, bootstrap_only: bool) -> Vec<ArchivedLambdaProxy> {
        let guard = self.archived_bytes.read();
        let mut items: Vec<(&LambdaProxyKey, &ArchivedLambdaProxyEntry)> = guard
            .iter()
            .filter(|(_, entry)| !bootstrap_only || entry.is_bootstrap_caller)
            .collect();
        items.sort_unstable_by(|a, b| a.0.cmp(b.0));
        items
            .into_iter()
            .map(|(k, e)| ArchivedLambdaProxy {
                caller: k.caller.clone(),
                interface_method_name: k.interface_method_name.clone(),
                factory_type: k.factory_type.clone(),
                interface_method_type: k.interface_method_type.clone(),
                implementation_member: k.implementation_member.clone(),
                dynamic_method_type: k.dynamic_method_type.clone(),
                caller_fingerprint: e.caller_fingerprint,
                is_bootstrap_caller: e.is_bootstrap_caller,
                class_bytes: e.class_bytes.clone(),
            })
            .collect()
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

fn describe_member_type_array(obj: &GcObject) -> Option<String> {
    let (_, elems) = Value::Object(Some(obj.clone())).as_class_vec_ref().ok()?;
    let Value::Object(rtype) = elems.first()? else {
        return None;
    };
    let rdesc = Class::convert_to_descriptor(&describe_class(rtype.as_ref()));
    let mut pdesc = String::new();
    for elem in elems.iter().skip(1) {
        let Value::Object(Some(pt)) = elem else {
            continue;
        };
        if let Ok((_, inner)) = Value::Object(Some(pt.clone())).as_class_vec_ref() {
            for p in &inner {
                if let Value::Object(opt) = p {
                    pdesc.push_str(&Class::convert_to_descriptor(&describe_class(opt.as_ref())));
                }
            }
        } else {
            pdesc.push_str(&Class::convert_to_descriptor(&describe_class(Some(pt))));
        }
    }
    Some(format!("({pdesc}){rdesc}"))
}

fn describe_member_type(value: Option<&GcObject>) -> String {
    let Some(obj) = value else {
        return String::new();
    };
    if let Ok(s) = Value::Object(Some(obj.clone())).as_string() {
        return s;
    }
    if let Ok(cls) = obj.object_class() {
        match cls.name() {
            "java/lang/invoke/MethodType" => return describe_method_type(Some(obj)),
            "java/lang/Class" => return Class::convert_to_descriptor(&describe_class(Some(obj))),
            name if name.starts_with('[') => {
                if let Some(desc) = describe_member_type_array(obj) {
                    return desc;
                }
            }
            _ => {}
        }
    }
    describe_method_type(Some(obj))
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
            Value::Object(opt) => Some(describe_member_type(opt.as_ref())),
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

fn is_bootstrap_class(class: &Class) -> bool {
    class
        .class_loader()
        .ok()
        .flatten()
        .is_none_or(|loader| loader.loader_type() == Some(ClassLoaderType::Bootstrap))
}

#[intrinsic_method(
    "java/lang/invoke/LambdaProxyClassArchive.addToArchive(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MemberName;Ljava/lang/invoke/MethodType;Ljava/lang/Class;)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn add_to_archive<T: Thread + 'static>(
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

    let caller_class = if let Some(caller_obj) = &caller {
        get_class_no_init(&*thread, &Value::Object(Some(caller_obj.clone())))
            .await
            .ok()
    } else {
        None
    };
    if caller_class.as_ref().is_some_and(|cls| cls.is_unloadable()) {
        return Ok(None);
    }

    archive
        .entries
        .write()
        .insert(key.clone(), proxy_class.clone());

    if CdsState::for_vm(&*vm)?.is_dumping_archive()
        && let Some(caller_cls) = caller_class
        && let Ok(proxy_cls) = get_class_no_init(&*thread, &Value::Object(Some(proxy_class))).await
    {
        let proxy_ptr = Arc::as_ptr(&proxy_cls) as usize;
        let class_bytes = archive.staged_bytes.write().remove(&proxy_ptr).or_else(|| {
            let mut bytes = Vec::new();
            proxy_cls.class_file().to_bytes(&mut bytes).ok()?;
            Some(bytes)
        });
        if let Some(class_bytes) = class_bytes {
            let is_bootstrap_caller = is_bootstrap_class(&caller_cls);
            let caller_fingerprint = if is_bootstrap_caller {
                0
            } else {
                caller_cls.classfile_checksum()
            };
            archive.archived_bytes.write().insert(
                key,
                ArchivedLambdaProxyEntry {
                    caller_fingerprint,
                    is_bootstrap_caller,
                    class_bytes,
                },
            );
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "java/lang/invoke/LambdaProxyClassArchive.findFromArchive(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MemberName;Ljava/lang/invoke/MethodType;)Ljava/lang/Class;",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn find_from_archive<T: Thread + 'static>(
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
    let cached_entry = archive.entries.read().get(&key).cloned();
    if let Some(found) = cached_entry {
        return Ok(Some(Value::Object(Some(found))));
    }

    let archived_entry = archive.archived_bytes.read().get(&key).cloned();
    let Some(archived) = archived_entry else {
        tracing::debug!("LambdaProxyClassArchive.findFromArchive miss: key={key:?}");
        return Ok(Some(Value::Object(None)));
    };
    let Some(caller_obj) = caller else {
        return Ok(Some(Value::Object(None)));
    };
    if InstrumentationManager::try_for_vm(&*vm).is_some_and(|mgr| mgr.has_active_transformers()) {
        return Ok(Some(Value::Object(None)));
    }
    let caller_val = Value::Object(Some(caller_obj));
    let Ok(caller_cls) = get_class_no_init(&*thread, &caller_val).await else {
        return Ok(Some(Value::Object(None)));
    };
    if caller_cls.is_unloadable() {
        tracing::debug!(
            "LambdaProxyClassArchive.findFromArchive skip unloadable caller={}",
            caller_cls.name()
        );
        return Ok(Some(Value::Object(None)));
    }
    let caller_is_bootstrap = is_bootstrap_class(&caller_cls);
    if caller_is_bootstrap != archived.is_bootstrap_caller {
        tracing::debug!(
            "LambdaProxyClassArchive.findFromArchive bootstrap mismatch: caller={} actual={} archived={}",
            caller_cls.name(),
            caller_is_bootstrap,
            archived.is_bootstrap_caller
        );
        return Ok(Some(Value::Object(None)));
    }
    if !caller_is_bootstrap && caller_cls.classfile_checksum() != archived.caller_fingerprint {
        tracing::debug!(
            "LambdaProxyClassArchive.findFromArchive fingerprint mismatch: caller={} actual={} archived={}",
            caller_cls.name(),
            caller_cls.classfile_checksum(),
            archived.caller_fingerprint
        );
        return Ok(Some(Value::Object(None)));
    }
    tracing::debug!("LambdaProxyClassArchive.findFromArchive HIT: key={key:?}");

    let defined = define_hidden_nestmate_class(
        &thread,
        &caller_val,
        &caller_cls,
        &archived.class_bytes,
        true,
        true,
    )
    .await?;
    if let Value::Object(Some(mirror)) = &defined {
        archive.entries.write().insert(key, mirror.clone());
    }
    Ok(Some(defined))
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
        )
        .await?;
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
        )
        .await?;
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
        )
        .await?;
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
        add_to_archive(thread.clone(), Parameters::new(registration)).await?;
        for ty in [factory, implementation_type] {
            thread
                .invoke(
                    "java/lang/invoke/MethodType",
                    "toMethodDescriptorString()Ljava/lang/String;",
                    &[ty],
                )
                .await?;
        }
        let found = find_from_archive(thread.clone(), Parameters::new(arguments.clone())).await?;
        assert_eq!(found, Some(proxy));
        let mut different = arguments;
        different.pop();
        different.push(
            method_type("(Ljava/lang/Integer;Ljava/lang/Integer;)Ljava/lang/CharSequence;").await?,
        );
        assert_eq!(
            find_from_archive(thread, Parameters::new(different)).await?,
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
        )
        .await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn seeded_archived_proxy_defines_hidden_nestmate_and_validates_fingerprint() -> Result<()>
    {
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, JAVA_17};

        let (vm, thread) = crate::test::thread().await?;
        let caller_cls = thread.class("java/lang/String").await?;
        let caller_val = caller_cls.to_object(&thread).await?;

        // Build a minimal valid hidden lambda proxy classfile in java/lang.
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("java/lang/String$$Lambda")?;
        let super_class = cp.add_class("java/lang/Object")?;
        let iface = cp.add_class("java/lang/Runnable")?;
        let cf = ClassFile {
            version: JAVA_17,
            constant_pool: cp,
            access_flags: ClassAccessFlags::FINAL | ClassAccessFlags::SUPER,
            this_class,
            super_class,
            interfaces: vec![iface],
            ..Default::default()
        };
        let mut class_bytes = Vec::new();
        cf.to_bytes(&mut class_bytes)?;

        let archive = LambdaProxyArchive::for_vm(&*vm)?;
        archive.seed_archived_proxies(vec![ArchivedLambdaProxy {
            caller: "java.lang.String".to_string(),
            interface_method_name: "run".to_string(),
            factory_type: "<null>".to_string(),
            interface_method_type: "<null>".to_string(),
            implementation_member: "<null>".to_string(),
            dynamic_method_type: "<null>".to_string(),
            caller_fingerprint: 0,
            is_bootstrap_caller: true,
            class_bytes: class_bytes.clone(),
        }]);

        let method_name = "run".to_object(&thread).await?;
        let found = find_from_archive(
            thread.clone(),
            Parameters::new(vec![
                caller_val.clone(),
                method_name.clone(),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await?
        .expect("result");
        assert!(
            !found.is_null(),
            "archived bootstrap lambda proxy must load"
        );
        let defined = get_class_no_init(&*thread, &found).await?;
        assert!(defined.is_hidden());
        assert!(!defined.is_weak_hidden());
        assert_eq!(defined.module_name()?.as_deref(), Some("java.base"));

        // Mismatched bootstrap/app loader flag must safely miss (return null).
        archive.seed_archived_proxies(vec![ArchivedLambdaProxy {
            caller: "java.lang.String".to_string(),
            interface_method_name: "other".to_string(),
            factory_type: "<null>".to_string(),
            interface_method_type: "<null>".to_string(),
            implementation_member: "<null>".to_string(),
            dynamic_method_type: "<null>".to_string(),
            caller_fingerprint: 12345,
            is_bootstrap_caller: false,
            class_bytes,
        }]);
        let other_name = "other".to_object(&thread).await?;
        let missed = find_from_archive(
            thread,
            Parameters::new(vec![
                caller_val,
                other_name,
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await?;
        assert_eq!(missed, Some(Value::Object(None)));
        Ok(())
    }
}
