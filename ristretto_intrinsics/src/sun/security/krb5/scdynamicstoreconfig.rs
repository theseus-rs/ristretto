use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{Any, GreaterThan, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
#[cfg(any(target_os = "macos", test))]
use ristretto_types::JavaObject;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Debug, Eq, PartialEq)]
enum ConfigNode {
    String(String),
    Integer(i32),
    Long(i64),
    Array(Vec<Self>),
    Dict(Vec<(String, Self)>),
}

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Debug)]
struct DynamicKerberosConfig {
    realms: Vec<(String, Option<ConfigNode>)>,
    domain_realm_mappings: Vec<Vec<(String, String)>>,
    has_mappings_key: bool,
}

#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "macOS SCDynamicStoreConfig requires SystemConfiguration.framework and CoreFoundation FFI"
)]
mod macos_ffi {
    use super::{ConfigNode, DynamicKerberosConfig};
    use core_foundation_sys::array::{
        CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFArrayRef,
    };
    use core_foundation_sys::base::{
        CFAllocatorRef, CFGetTypeID, CFIndex, CFRange, CFRelease, CFTypeRef, kCFAllocatorDefault,
    };
    use core_foundation_sys::dictionary::{
        CFDictionaryGetCount, CFDictionaryGetKeysAndValues, CFDictionaryGetTypeID, CFDictionaryRef,
    };
    use core_foundation_sys::number::{CFNumberGetTypeID, CFNumberGetValue, kCFNumberSInt64Type};
    use core_foundation_sys::propertylist::CFPropertyListRef;
    use core_foundation_sys::string::{
        CFStringCreateWithBytes, CFStringGetBytes, CFStringGetLength, CFStringGetTypeID,
        CFStringRef, kCFStringEncodingUTF8,
    };
    use std::ffi::c_void;
    use std::ptr;

    type SCDynamicStoreRef = *const c_void;

    #[link(name = "SystemConfiguration", kind = "framework")]
    unsafe extern "C" {
        fn SCDynamicStoreCreate(
            allocator: CFAllocatorRef,
            name: CFStringRef,
            callout: *const c_void,
            context: *const c_void,
        ) -> SCDynamicStoreRef;
        fn SCDynamicStoreCopyValue(store: SCDynamicStoreRef, key: CFStringRef)
        -> CFPropertyListRef;
    }

    struct OwnedCf(CFTypeRef);

    impl OwnedCf {
        fn new(ptr: CFTypeRef) -> Option<Self> {
            if ptr.is_null() { None } else { Some(Self(ptr)) }
        }

        fn as_ptr(&self) -> CFTypeRef {
            self.0
        }
    }

    impl Drop for OwnedCf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was created/copied by CoreFoundation or SystemConfiguration.
                unsafe {
                    CFRelease(self.0);
                }
            }
        }
    }

    fn create_cf_string(text: &str) -> Option<OwnedCf> {
        let len = CFIndex::try_from(text.len()).ok()?;
        // SAFETY: `text` is valid UTF-8 of length `len`.
        let raw = unsafe {
            CFStringCreateWithBytes(
                kCFAllocatorDefault,
                text.as_ptr(),
                len,
                kCFStringEncodingUTF8,
                0,
            )
        };
        OwnedCf::new(raw.cast())
    }

    fn cf_string_to_rust(cf_str: CFStringRef) -> Option<String> {
        if cf_str.is_null() {
            return None;
        }
        // SAFETY: `cf_str` is a valid non-null `CFStringRef`.
        let utf16_len = unsafe { CFStringGetLength(cf_str) };
        if utf16_len <= 0 {
            return Some(String::new());
        }
        let range = CFRange {
            location: 0,
            length: utf16_len,
        };
        let mut used_len: CFIndex = 0;
        // SAFETY: Sizing query for UTF-8 conversion.
        let _ = unsafe {
            CFStringGetBytes(
                cf_str,
                range,
                kCFStringEncodingUTF8,
                0,
                0,
                ptr::null_mut(),
                0,
                &raw mut used_len,
            )
        };
        let byte_len = usize::try_from(used_len).ok()?;
        let mut bytes = vec![0u8; byte_len];
        // SAFETY: `bytes` has length `used_len`.
        let converted = unsafe {
            CFStringGetBytes(
                cf_str,
                range,
                kCFStringEncodingUTF8,
                0,
                0,
                bytes.as_mut_ptr(),
                used_len,
                &raw mut used_len,
            )
        };
        if converted <= 0 {
            return None;
        }
        let written = usize::try_from(used_len).unwrap_or(0).min(bytes.len());
        bytes.truncate(written);
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn cf_to_node(ptr: CFTypeRef, depth: usize) -> Option<ConfigNode> {
        if ptr.is_null() || depth > 16 {
            return None;
        }
        // SAFETY: CoreFoundation type ID checks are safe on valid CFTypeRef pointers.
        let tid = unsafe { CFGetTypeID(ptr) };
        // SAFETY: Type ID functions are thread-safe.
        if tid == unsafe { CFStringGetTypeID() } {
            return cf_string_to_rust(ptr.cast()).map(ConfigNode::String);
        }
        // SAFETY: Type ID functions are thread-safe.
        if tid == unsafe { CFNumberGetTypeID() } {
            // CoreFoundation can truncate a wide integer when asked for its 32-bit value.
            let mut value: i64 = 0;
            // SAFETY: the type ID identifies a CFNumber and the output holds a signed 64-bit value.
            if unsafe { CFNumberGetValue(ptr.cast(), kCFNumberSInt64Type, (&raw mut value).cast()) }
            {
                return Some(
                    i32::try_from(value).map_or(ConfigNode::Long(value), ConfigNode::Integer),
                );
            }
            return None;
        }
        // SAFETY: Type ID functions are thread-safe.
        if tid == unsafe { CFArrayGetTypeID() } {
            let array: CFArrayRef = ptr.cast();
            // SAFETY: `array` is a valid `CFArrayRef`.
            let count = unsafe { CFArrayGetCount(array) };
            let mut items = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
            for index in 0..count {
                // SAFETY: `index < count`.
                let elem = unsafe { CFArrayGetValueAtIndex(array, index) };
                if let Some(node) = cf_to_node(elem, depth + 1) {
                    items.push(node);
                }
            }
            return Some(ConfigNode::Array(items));
        }
        // SAFETY: Type ID functions are thread-safe.
        if tid == unsafe { CFDictionaryGetTypeID() } {
            let dict: CFDictionaryRef = ptr.cast();
            // SAFETY: `dict` is a valid `CFDictionaryRef`.
            let count = unsafe { CFDictionaryGetCount(dict) };
            let len = usize::try_from(count).unwrap_or(0);
            let mut keys = vec![ptr::null::<c_void>(); len];
            let mut vals = vec![ptr::null::<c_void>(); len];
            if len > 0 {
                // SAFETY: `keys` and `vals` have length `len`.
                unsafe {
                    CFDictionaryGetKeysAndValues(dict, keys.as_mut_ptr(), vals.as_mut_ptr());
                }
            }
            let mut entries = Vec::with_capacity(len);
            // SAFETY: Type ID function is thread-safe.
            let str_tid = unsafe { CFStringGetTypeID() };
            for (k_ptr, v_ptr) in keys.into_iter().zip(vals) {
                if k_ptr.is_null() || v_ptr.is_null() {
                    continue;
                }
                // SAFETY: `k_ptr` is a valid CFTypeRef from `dict`.
                if unsafe { CFGetTypeID(k_ptr) } != str_tid {
                    continue;
                }
                if let (Some(key), Some(val)) = (
                    cf_string_to_rust(k_ptr.cast()),
                    cf_to_node(v_ptr, depth + 1),
                ) {
                    entries.push((key, val));
                }
            }
            return Some(ConfigNode::Dict(entries));
        }
        None
    }

    pub(super) fn read_dynamic_store() -> Option<DynamicKerberosConfig> {
        let session_name = create_cf_string("java-kerberos")?;
        // SAFETY: Creates a read-only SystemConfiguration dynamic store session.
        let store_raw = unsafe {
            SCDynamicStoreCreate(
                kCFAllocatorDefault,
                session_name.as_ptr().cast(),
                ptr::null(),
                ptr::null(),
            )
        };
        let store = OwnedCf::new(store_raw)?;

        let realms_key = create_cf_string("Kerberos-Default-Realms")?;
        // SAFETY: Queries `"Kerberos-Default-Realms"` from the dynamic store.
        let realms_val_raw =
            unsafe { SCDynamicStoreCopyValue(store.as_ptr(), realms_key.as_ptr().cast()) };
        let realms_val = OwnedCf::new(realms_val_raw)?;
        // SAFETY: Verifies returned value is a `CFArray`.
        if unsafe { CFGetTypeID(realms_val.as_ptr()) != CFArrayGetTypeID() } {
            return None;
        }
        let realms_arr: CFArrayRef = realms_val.as_ptr().cast();
        // SAFETY: `realms_arr` is a `CFArrayRef`.
        let realm_count = unsafe { CFArrayGetCount(realms_arr) };
        let mut realms = Vec::with_capacity(usize::try_from(realm_count).unwrap_or(0));
        // SAFETY: Type ID function is thread-safe.
        let str_tid = unsafe { CFStringGetTypeID() };
        // SAFETY: Type ID function is thread-safe.
        let dict_tid = unsafe { CFDictionaryGetTypeID() };

        for index in 0..realm_count {
            // SAFETY: `index < realm_count`.
            let elem = unsafe { CFArrayGetValueAtIndex(realms_arr, index) };
            if elem.is_null() {
                continue;
            }
            // SAFETY: `elem` is a valid CFTypeRef.
            if unsafe { CFGetTypeID(elem) } != str_tid {
                continue;
            }
            let Some(realm_name) = cf_string_to_rust(elem.cast()) else {
                continue;
            };
            let entry_key = create_cf_string(&format!("Kerberos:{realm_name}"));
            let realm_node = entry_key.and_then(|key| {
                // SAFETY: Queries `"Kerberos:<realm>"` from the dynamic store.
                let raw = unsafe { SCDynamicStoreCopyValue(store.as_ptr(), key.as_ptr().cast()) };
                let owned = OwnedCf::new(raw)?;
                // SAFETY: Checks that per-realm entry is a `CFDictionary`.
                if unsafe { CFGetTypeID(owned.as_ptr()) != dict_tid } {
                    return None;
                }
                cf_to_node(owned.as_ptr(), 0)
            });
            realms.push((realm_name, realm_node));
        }

        let mut domain_realm_mappings = Vec::new();
        let mut has_mappings_key = false;
        if let Some(mappings_key) = create_cf_string("Kerberos-Domain-Realm-Mappings") {
            // SAFETY: Queries `"Kerberos-Domain-Realm-Mappings"` from the dynamic store.
            let raw =
                unsafe { SCDynamicStoreCopyValue(store.as_ptr(), mappings_key.as_ptr().cast()) };
            if let Some(owned) = OwnedCf::new(raw) {
                // SAFETY: Checks returned property is a `CFArray`.
                if unsafe { CFGetTypeID(owned.as_ptr()) == CFArrayGetTypeID() } {
                    has_mappings_key = true;
                    if let Some(ConfigNode::Array(items)) = cf_to_node(owned.as_ptr(), 0) {
                        for item in items {
                            let ConfigNode::Dict(pairs) = item else {
                                continue;
                            };
                            let map: Vec<(String, String)> = pairs
                                .into_iter()
                                .filter_map(|(k, v)| match v {
                                    ConfigNode::String(s) => Some((k, s)),
                                    _ => None,
                                })
                                .collect();
                            domain_realm_mappings.push(map);
                        }
                    }
                }
            }
        }

        Some(DynamicKerberosConfig {
            realms,
            domain_realm_mappings,
            has_mappings_key,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use core_foundation_sys::data::CFDataCreate;
        use core_foundation_sys::propertylist::{
            CFPropertyListCreateWithData, kCFPropertyListImmutable,
        };

        #[test]
        fn realm_property_list_preserves_strings_numbers_and_nested_arrays() {
            let xml = r#"<plist version="1.0"><dict><key>kdc</key><array>
                <string>krb.münchen.example</string><string></string>
                <integer>88</integer><integer>2147483647</integer><integer>4294967296</integer>
                <integer>-2147483648</integer><integer>-2147483649</integer><true/>
                </array></dict></plist>"#
                .as_bytes();
            // SAFETY: the byte slice lives through the call and its length fits CFIndex.
            let data = unsafe {
                CFDataCreate(
                    kCFAllocatorDefault,
                    xml.as_ptr(),
                    CFIndex::try_from(xml.len()).unwrap(),
                )
            };
            let data = OwnedCf::new(data.cast()).expect("property list bytes");
            // SAFETY: data owns a live CFData and the optional format and error outputs may be null.
            let plist = unsafe {
                CFPropertyListCreateWithData(
                    kCFAllocatorDefault,
                    data.as_ptr().cast(),
                    kCFPropertyListImmutable,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            let plist = OwnedCf::new(plist).expect("parse XML property list");
            assert_eq!(
                cf_to_node(plist.as_ptr(), 0),
                Some(ConfigNode::Dict(vec![(
                    "kdc".to_string(),
                    ConfigNode::Array(vec![
                        ConfigNode::String("krb.münchen.example".to_string()),
                        ConfigNode::String(String::new()),
                        ConfigNode::Integer(88),
                        ConfigNode::Integer(i32::MAX),
                        ConfigNode::Long(4_294_967_296),
                        ConfigNode::Integer(i32::MIN),
                        ConfigNode::Long(-2_147_483_649),
                    ])
                )]))
            );
        }
    }
}

#[cfg(any(target_os = "macos", test))]
#[cfg_attr(target_family = "wasm", async_recursion::async_recursion(?Send))]
#[cfg_attr(not(target_family = "wasm"), async_recursion::async_recursion)]
async fn node_to_java_jdk8<T: Thread + 'static>(
    thread: &Arc<T>,
    node: &ConfigNode,
) -> Result<Value> {
    match node {
        ConfigNode::String(s) => s.as_str().to_object(thread).await,
        ConfigNode::Integer(i) => {
            thread
                .object("java/lang/Integer", "I", &[Value::Int(*i)])
                .await
        }
        ConfigNode::Long(l) => {
            thread
                .object("java/lang/Long", "J", &[Value::Long(*l)])
                .await
        }
        ConfigNode::Array(items) => {
            let vec_class = thread.class("java/util/Vector").await?;
            let add_method = vec_class.try_get_method("add", "(Ljava/lang/Object;)Z")?;
            let vector = thread.object("java/util/Vector", "", &[]).await?;
            for item in items {
                let elem = node_to_java_jdk8(thread, item).await?;
                let _ = thread
                    .execute(&vec_class, &add_method, &[vector.clone(), elem])
                    .await?;
            }
            Ok(vector)
        }
        ConfigNode::Dict(entries) => {
            let ht_class = thread.class("java/util/Hashtable").await?;
            let put_method = ht_class.try_get_method(
                "put",
                "(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
            )?;
            let hashtable = thread.object("java/util/Hashtable", "", &[]).await?;
            for (k, v) in entries {
                let key = k.as_str().to_object(thread).await?;
                let val = node_to_java_jdk8(thread, v).await?;
                let _ = thread
                    .execute(&ht_class, &put_method, &[hashtable.clone(), key, val])
                    .await?;
            }
            Ok(hashtable)
        }
    }
}

#[cfg(any(target_os = "macos", test))]
async fn build_jdk8_hashtable<T: Thread + 'static>(
    thread: &Arc<T>,
    config: &DynamicKerberosConfig,
) -> Result<Value> {
    if !config.has_mappings_key {
        return Ok(Value::Object(None));
    }
    let ht_class = thread.class("java/util/Hashtable").await?;
    let put_method = ht_class.try_get_method(
        "put",
        "(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
    )?;
    let root = thread.object("java/util/Hashtable", "", &[]).await?;

    if let Some((first_realm, _)) = config.realms.first() {
        let libdefaults = thread.object("java/util/Hashtable", "", &[]).await?;
        let k_dr = "default_realm".to_object(thread).await?;
        let v_dr = first_realm.as_str().to_object(thread).await?;
        let _ = thread
            .execute(&ht_class, &put_method, &[libdefaults.clone(), k_dr, v_dr])
            .await?;
        let k_ld = "libdefaults".to_object(thread).await?;
        let _ = thread
            .execute(&ht_class, &put_method, &[root.clone(), k_ld, libdefaults])
            .await?;

        let realms_table = thread.object("java/util/Hashtable", "", &[]).await?;
        for (realm, maybe_node) in &config.realms {
            if let Some(node) = maybe_node {
                let r_key = realm.as_str().to_object(thread).await?;
                let r_val = node_to_java_jdk8(thread, node).await?;
                let _ = thread
                    .execute(
                        &ht_class,
                        &put_method,
                        &[realms_table.clone(), r_key, r_val],
                    )
                    .await?;
            }
        }
        let k_realms = "realms".to_object(thread).await?;
        let _ = thread
            .execute(
                &ht_class,
                &put_method,
                &[root.clone(), k_realms, realms_table],
            )
            .await?;
    }

    if let Some(first_map) = config.domain_realm_mappings.first() {
        let dr_table = thread.object("java/util/Hashtable", "", &[]).await?;
        for (domain, realm) in first_map {
            let k = domain.as_str().to_object(thread).await?;
            let v = realm.as_str().to_object(thread).await?;
            let _ = thread
                .execute(&ht_class, &put_method, &[dr_table.clone(), k, v])
                .await?;
        }
        let k_dr = "domain_realm".to_object(thread).await?;
        let _ = thread
            .execute(&ht_class, &put_method, &[root.clone(), k_dr, dr_table])
            .await?;
    }

    Ok(root)
}

#[cfg(any(target_os = "macos", test))]
async fn build_jdk11_list<T: Thread + 'static>(
    thread: &Arc<T>,
    config: &DynamicKerberosConfig,
) -> Result<Value> {
    let list_class = thread.class("java/util/ArrayList").await?;
    let add_method = list_class.try_get_method("add", "(Ljava/lang/Object;)Z")?;
    let list = thread.object("java/util/ArrayList", "", &[]).await?;

    for (realm, maybe_node) in &config.realms {
        let Some(ConfigNode::Dict(entries)) = maybe_node else {
            continue;
        };
        let realm_val = realm.as_str().to_object(thread).await?;
        let _ = thread
            .execute(&list_class, &add_method, &[list.clone(), realm_val])
            .await?;
        for (k, v) in entries {
            if k == "kdc"
                && let ConfigNode::Array(kdcs) = v
            {
                for kdc in kdcs {
                    if let ConfigNode::Dict(kdc_fields) = kdc {
                        for (fk, fv) in kdc_fields {
                            if fk == "host"
                                && let ConfigNode::String(host) = fv
                            {
                                let host_val = host.as_str().to_object(thread).await?;
                                let _ = thread
                                    .execute(&list_class, &add_method, &[list.clone(), host_val])
                                    .await?;
                            }
                        }
                    }
                }
            }
        }
        // Null terminates this realm's KDC list.
        let _ = thread
            .execute(
                &list_class,
                &add_method,
                &[list.clone(), Value::Object(None)],
            )
            .await?;
    }

    // Required null sentinel terminating the realms section before domain-realm pairs.
    let _ = thread
        .execute(
            &list_class,
            &add_method,
            &[list.clone(), Value::Object(None)],
        )
        .await?;

    for map in &config.domain_realm_mappings {
        for (domain, realm) in map {
            let d_val = domain.as_str().to_object(thread).await?;
            let r_val = realm.as_str().to_object(thread).await?;
            let _ = thread
                .execute(&list_class, &add_method, &[list.clone(), d_val])
                .await?;
            let _ = thread
                .execute(&list_class, &add_method, &[list.clone(), r_val])
                .await?;
        }
    }

    Ok(list)
}

#[intrinsic_method(
    "sun/security/krb5/SCDynamicStoreConfig.getKerberosConfig()Ljava/util/Hashtable;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_kerberos_config_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(target_os = "macos")]
    {
        let Some(config) = macos_ffi::read_dynamic_store() else {
            return Ok(Some(Value::Object(None)));
        };
        Ok(Some(build_jdk8_hashtable(&thread, &config).await?))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = thread;
        Ok(Some(Value::Object(None)))
    }
}

#[intrinsic_method(
    "sun/security/krb5/SCDynamicStoreConfig.getKerberosConfig()Ljava/util/List;",
    GreaterThan(JAVA_8)
)]
pub async fn get_kerberos_config_1<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(target_os = "macos")]
    {
        let Some(config) = macos_ffi::read_dynamic_store() else {
            return Ok(Some(Value::Object(None)));
        };
        Ok(Some(build_jdk11_list(&thread, &config).await?))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = thread;
        Ok(Some(Value::Object(None)))
    }
}

#[intrinsic_method(
    "sun/security/krb5/SCDynamicStoreConfig.installNotificationCallback()V",
    Any
)]
pub fn install_notification_callback<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_config() -> DynamicKerberosConfig {
        DynamicKerberosConfig {
            realms: vec![(
                "EXAMPLE.COM".to_string(),
                Some(ConfigNode::Dict(vec![(
                    "kdc".to_string(),
                    ConfigNode::Array(vec![ConfigNode::Dict(vec![(
                        "host".to_string(),
                        ConfigNode::String("kdc.example.com".to_string()),
                    )])]),
                )])),
            )],
            domain_realm_mappings: vec![vec![(
                ".example.com".to_string(),
                "EXAMPLE.COM".to_string(),
            )]],
            has_mappings_key: true,
        }
    }

    #[tokio::test]
    async fn test_build_jdk11_list_format() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let list = build_jdk11_list(&thread, &sample_config()).await?;
        let list_class = thread.class("java/util/ArrayList").await?;
        let size_m = list_class.try_get_method("size", "()I")?;
        let get_m = list_class.try_get_method("get", "(I)Ljava/lang/Object;")?;

        // Expected: ["EXAMPLE.COM", "kdc.example.com", null, null, ".example.com", "EXAMPLE.COM"]
        let size = thread
            .execute(&list_class, &size_m, std::slice::from_ref(&list))
            .await?
            .expect("size")
            .as_i32()?;
        assert_eq!(size, 6);

        let item0 = thread
            .execute(&list_class, &get_m, &[list.clone(), Value::Int(0)])
            .await?
            .expect("0");
        assert_eq!(item0.as_string()?, "EXAMPLE.COM");
        let item1 = thread
            .execute(&list_class, &get_m, &[list.clone(), Value::Int(1)])
            .await?
            .expect("1");
        assert_eq!(item1.as_string()?, "kdc.example.com");
        let item2 = thread
            .execute(&list_class, &get_m, &[list.clone(), Value::Int(2)])
            .await?
            .expect("2");
        assert!(item2.is_null());
        let item3 = thread
            .execute(&list_class, &get_m, &[list.clone(), Value::Int(3)])
            .await?
            .expect("3");
        assert!(item3.is_null());
        let item4 = thread
            .execute(&list_class, &get_m, &[list.clone(), Value::Int(4)])
            .await?
            .expect("4");
        assert_eq!(item4.as_string()?, ".example.com");
        let item5 = thread
            .execute(&list_class, &get_m, &[list, Value::Int(5)])
            .await?
            .expect("5");
        assert_eq!(item5.as_string()?, "EXAMPLE.COM");
        Ok(())
    }

    #[tokio::test]
    async fn test_build_jdk8_hashtable_format() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let ht = build_jdk8_hashtable(&thread, &sample_config()).await?;
        let ht_class = thread.class("java/util/Hashtable").await?;
        let get_m = ht_class.try_get_method("get", "(Ljava/lang/Object;)Ljava/lang/Object;")?;

        let ld_key = "libdefaults".to_object(&thread).await?;
        let ld = thread
            .execute(&ht_class, &get_m, &[ht.clone(), ld_key])
            .await?
            .expect("libdefaults");
        let dr_key = "default_realm".to_object(&thread).await?;
        let default_realm = thread
            .execute(&ht_class, &get_m, &[ld, dr_key])
            .await?
            .expect("default_realm");
        assert_eq!(default_realm.as_string()?, "EXAMPLE.COM");
        Ok(())
    }

    #[tokio::test]
    async fn test_get_kerberos_config_live_and_callback() -> Result<()> {
        let (_vm8, thread8) = crate::test::java8_thread().await?;
        let res0 = get_kerberos_config_0(thread8, Parameters::default()).await?;
        assert!(res0.is_some());

        let (_vm, thread) = crate::test::thread().await?;
        let res1 = get_kerberos_config_1(thread.clone(), Parameters::default()).await?;
        assert!(res1.is_some());
        let cb = install_notification_callback(thread, Parameters::default())?;
        assert_eq!(cb, None);
        Ok(())
    }
}
