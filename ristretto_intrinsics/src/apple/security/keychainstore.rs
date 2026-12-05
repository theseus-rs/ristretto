use portable_atomic::{AtomicI64, Ordering};
use ristretto_classfile::JAVA_21;
use ristretto_classfile::VersionSpecification::{Any, GreaterThan, LessThanOrEqual};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

#[expect(
    unsafe_code,
    reason = "macOS KeychainStore requires Security.framework and CoreFoundation FFI calls"
)]
mod security_ffi {
    use core_foundation_sys::array::{
        CFArrayCreate, CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef, kCFTypeArrayCallBacks,
    };
    use core_foundation_sys::base::{
        CFGetTypeID, CFIndex, CFRange, CFRelease, CFRetain, CFTypeID, CFTypeRef,
        kCFAllocatorDefault,
    };
    use core_foundation_sys::data::{CFDataCreate, CFDataGetBytePtr, CFDataGetLength, CFDataRef};
    use core_foundation_sys::dictionary::{
        CFDictionaryCreate, CFDictionaryGetCount, CFDictionaryGetKeysAndValues,
        CFDictionaryGetValue, CFDictionaryRef, kCFTypeDictionaryKeyCallBacks,
        kCFTypeDictionaryValueCallBacks,
    };
    use core_foundation_sys::number::{
        CFNumberGetTypeID, CFNumberGetValue, kCFBooleanTrue, kCFNumberSInt32Type,
        kCFNumberSInt64Type,
    };
    use core_foundation_sys::string::{
        CFStringCreateWithCharacters, CFStringGetBytes, CFStringGetLength, CFStringGetTypeID,
        CFStringRef, kCFStringEncodingUTF8,
    };
    use std::collections::HashSet;
    use std::ffi::{CStr, c_char, c_void};
    use std::ptr;

    pub(super) type OSStatus = i32;
    pub(super) type SecKeychainRef = *mut c_void;
    pub(super) type SecKeychainItemRef = *mut c_void;
    pub(super) type SecCertificateRef = *mut c_void;
    pub(super) type SecIdentityRef = *mut c_void;
    pub(super) type SecKeyRef = *mut c_void;
    pub(super) type SecPolicyRef = *mut c_void;
    pub(super) type SecTrustRef = *mut c_void;
    pub(super) type CFErrorRef = *mut c_void;

    pub(super) const ERR_SEC_SUCCESS: OSStatus = 0;
    pub(super) const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25_300;

    const TRUST_DOMAIN_USER: u32 = 0;
    const TRUST_DOMAIN_ADMIN: u32 = 1;
    const TRUST_DOMAIN_SYSTEM: u32 = 2;

    const SEC_LABEL_ITEM_ATTR: u32 = u32::from_be_bytes(*b"labl");
    const SEC_CREATION_DATE_ITEM_ATTR: u32 = u32::from_be_bytes(*b"cdat");

    const SEC_FORMAT_WRAPPED_PKCS8: u32 = 5;
    const SEC_FORMAT_X509_CERT: u32 = 9;
    const SEC_FORMAT_PKCS12: u32 = 12;

    const SEC_ITEM_TYPE_PRIVATE_KEY: u32 = 1;
    const SEC_ITEM_TYPE_CERTIFICATE: u32 = 4;

    const SYSTEM_ROOT_KEYCHAIN_PATH: &CStr =
        c"/System/Library/Keychains/SystemRootCertificates.keychain";

    #[repr(C)]
    struct SecKeychainAttribute {
        tag: u32,
        length: u32,
        data: *mut c_void,
    }

    #[repr(C)]
    struct SecKeychainAttributeList {
        count: u32,
        attr: *mut SecKeychainAttribute,
    }

    #[repr(C)]
    struct SecItemImportExportKeyParameters {
        version: u32,
        flags: u32,
        passphrase: CFTypeRef,
        alert_title: CFStringRef,
        alert_prompt: CFStringRef,
        access_ref: CFTypeRef,
        key_usage: CFArrayRef,
        key_attributes: CFArrayRef,
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecKeychainOpen(path_name: *const c_char, keychain: *mut SecKeychainRef) -> OSStatus;
        fn SecKeychainCopyDefault(keychain: *mut SecKeychainRef) -> OSStatus;

        static kSecClass: CFStringRef;
        static kSecClassCertificate: CFStringRef;
        static kSecClassIdentity: CFStringRef;
        static kSecMatchLimit: CFStringRef;
        static kSecMatchLimitAll: CFStringRef;
        static kSecMatchSearchList: CFStringRef;
        static kSecReturnRef: CFStringRef;
        fn SecItemCopyMatching(query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;

        fn SecCertificateCopyData(certificate: SecCertificateRef) -> CFDataRef;
        fn SecCertificateCopySubjectSummary(certificate: SecCertificateRef) -> CFStringRef;
        fn SecCertificateCopyCommonName(
            certificate: SecCertificateRef,
            common_name: *mut CFStringRef,
        ) -> OSStatus;
        fn SecIdentityCopyCertificate(
            identity_ref: SecIdentityRef,
            certificate_ref: *mut SecCertificateRef,
        ) -> OSStatus;
        fn SecIdentityCopyPrivateKey(
            identity_ref: SecIdentityRef,
            private_key_ref: *mut SecKeyRef,
        ) -> OSStatus;

        static kSecPolicyOid: CFStringRef;
        fn SecPolicyGetTypeID() -> CFTypeID;
        fn SecTrustSettingsCopyTrustSettings(
            cert_ref: SecCertificateRef,
            domain: u32,
            trust_settings: *mut CFArrayRef,
        ) -> OSStatus;
        fn SecTrustSettingsCopyCertificates(domain: u32, cert_array: *mut CFArrayRef) -> OSStatus;
        fn SecPolicyCopyProperties(policy_ref: SecPolicyRef) -> CFDictionaryRef;
        fn SecPolicyCreateBasicX509() -> SecPolicyRef;

        fn SecTrustCreateWithCertificates(
            certificates: CFTypeRef,
            policies: CFTypeRef,
            trust: *mut SecTrustRef,
        ) -> OSStatus;
        fn SecTrustEvaluateWithError(trust: SecTrustRef, error: *mut CFErrorRef) -> bool;
        fn SecTrustCopyCertificateChain(trust: SecTrustRef) -> CFArrayRef;

        fn SecKeychainItemCopyContent(
            item_ref: SecKeychainItemRef,
            item_class: *mut u32,
            attr_list: *mut SecKeychainAttributeList,
            length: *mut u32,
            out_data: *mut *mut c_void,
        ) -> OSStatus;
        fn SecKeychainItemFreeContent(
            attr_list: *mut SecKeychainAttributeList,
            data: *mut c_void,
        ) -> OSStatus;
        fn SecKeychainItemModifyContent(
            item_ref: SecKeychainItemRef,
            attr_list: *const SecKeychainAttributeList,
            length: u32,
            data: *const c_void,
        ) -> OSStatus;
        fn SecKeychainItemDelete(item_ref: SecKeychainItemRef) -> OSStatus;

        fn SecItemExport(
            sec_item_or_array: CFTypeRef,
            output_format: u32,
            flags: u32,
            key_params: *const SecItemImportExportKeyParameters,
            exported_data: *mut CFDataRef,
        ) -> OSStatus;
        fn SecItemImport(
            imported_data: CFDataRef,
            file_name_or_extension: CFStringRef,
            input_format: *mut u32,
            item_type: *mut u32,
            flags: u32,
            key_params: *const SecItemImportExportKeyParameters,
            import_keychain: SecKeychainRef,
            out_items: *mut CFArrayRef,
        ) -> OSStatus;
    }

    /// Owns a retained CoreFoundation object reference and releases it on drop.
    pub(super) struct RetainedCf(CFTypeRef);

    // SAFETY: CoreFoundation Security references (`SecCertificateRef`, `SecKeyRef`,
    // `SecKeychainItemRef`) are reference-counted immutable/thread-safe opaque handles managed
    // through `CFRetain`/`CFRelease`.
    unsafe impl Send for RetainedCf {}
    // SAFETY: See above.
    unsafe impl Sync for RetainedCf {}

    impl RetainedCf {
        pub(super) fn from_owned(ptr: CFTypeRef) -> Option<Self> {
            if ptr.is_null() { None } else { Some(Self(ptr)) }
        }

        pub(super) fn from_borrowed(ptr: CFTypeRef) -> Option<Self> {
            if ptr.is_null() {
                None
            } else {
                // SAFETY: `ptr` is a valid non-null CoreFoundation reference.
                unsafe {
                    CFRetain(ptr);
                }
                Some(Self(ptr))
            }
        }

        pub(super) fn retain_clone(&self) -> Self {
            // SAFETY: `self.0` is always a valid retained CoreFoundation reference.
            unsafe {
                CFRetain(self.0);
            }
            Self(self.0)
        }

        pub(super) fn as_ptr(&self) -> CFTypeRef {
            self.0
        }
    }

    impl Drop for RetainedCf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is owned by this wrapper and released exactly once.
                unsafe {
                    CFRelease(self.0);
                }
            }
        }
    }

    pub(super) struct ScannedTrustedCert {
        pub(super) alias: String,
        pub(super) trust_tokens: Vec<Option<String>>,
        pub(super) cert_ref: RetainedCf,
        pub(super) creation_ms: i64,
        pub(super) der: Vec<u8>,
    }

    pub(super) struct ScannedKeyEntry {
        pub(super) alias: String,
        pub(super) creation_ms: i64,
        pub(super) key_ref: RetainedCf,
        pub(super) chain_refs: Vec<RetainedCf>,
        pub(super) chain_ders: Vec<Vec<u8>>,
    }

    pub(super) struct ScanResults {
        pub(super) trusted_certs: Vec<ScannedTrustedCert>,
        pub(super) key_entries: Vec<ScannedKeyEntry>,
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
        let mut used_buf_len: CFIndex = 0;
        // SAFETY: Passing null buffer queries the required UTF-8 byte length.
        let _ = unsafe {
            CFStringGetBytes(
                cf_str,
                range,
                kCFStringEncodingUTF8,
                0,
                0,
                ptr::null_mut(),
                0,
                &raw mut used_buf_len,
            )
        };
        let byte_len = usize::try_from(used_buf_len).ok()?;
        let mut bytes = vec![0u8; byte_len];
        // SAFETY: `bytes` has capacity for `used_buf_len` bytes.
        let converted = unsafe {
            CFStringGetBytes(
                cf_str,
                range,
                kCFStringEncodingUTF8,
                0,
                0,
                bytes.as_mut_ptr(),
                used_buf_len,
                &raw mut used_buf_len,
            )
        };
        if converted <= 0 {
            return None;
        }
        let written = usize::try_from(used_buf_len).unwrap_or(0).min(bytes.len());
        bytes.truncate(written);
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn cf_data_to_vec(cf_data: CFDataRef) -> Option<Vec<u8>> {
        if cf_data.is_null() {
            return None;
        }
        // SAFETY: `cf_data` is a valid `CFDataRef`.
        let len = unsafe { CFDataGetLength(cf_data) };
        let len_usize = usize::try_from(len).ok()?;
        if len_usize == 0 {
            return Some(Vec::new());
        }
        // SAFETY: `cf_data` contains at least `len_usize` valid bytes.
        let ptr = unsafe { CFDataGetBytePtr(cf_data) };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: `ptr` is valid for `len_usize` bytes while `cf_data` is alive.
        let slice = unsafe { std::slice::from_raw_parts(ptr, len_usize) };
        Some(slice.to_vec())
    }

    fn create_cf_string_from_utf16(chars: &[u16]) -> Option<RetainedCf> {
        let len = CFIndex::try_from(chars.len()).ok()?;
        // SAFETY: `chars` is a valid UTF-16 slice of length `len`.
        let cf_str =
            unsafe { CFStringCreateWithCharacters(kCFAllocatorDefault, chars.as_ptr(), len) };
        RetainedCf::from_owned(cf_str.cast())
    }

    fn create_cf_data(bytes: &[u8]) -> Option<RetainedCf> {
        let len = CFIndex::try_from(bytes.len()).ok()?;
        // SAFETY: `bytes` is a valid byte slice of length `len`.
        let cf_data = unsafe { CFDataCreate(kCFAllocatorDefault, bytes.as_ptr(), len) };
        RetainedCf::from_owned(cf_data.cast())
    }

    fn parse_keychain_creation_date(raw: &[u8]) -> i64 {
        let trimmed = raw
            .iter()
            .copied()
            .take_while(|&byte| byte != 0)
            .collect::<Vec<u8>>();
        let Ok(text) = std::str::from_utf8(&trimmed) else {
            return 0;
        };
        if text.len() < 14 {
            return 0;
        }
        let Some(year) = text.get(0..4).and_then(|s| s.parse::<i64>().ok()) else {
            return 0;
        };
        let Some(month) = text.get(4..6).and_then(|s| s.parse::<u32>().ok()) else {
            return 0;
        };
        let Some(day) = text.get(6..8).and_then(|s| s.parse::<u32>().ok()) else {
            return 0;
        };
        let Some(hour) = text.get(8..10).and_then(|s| s.parse::<i64>().ok()) else {
            return 0;
        };
        let Some(minute) = text.get(10..12).and_then(|s| s.parse::<i64>().ok()) else {
            return 0;
        };
        let Some(second) = text.get(12..14).and_then(|s| s.parse::<i64>().ok()) else {
            return 0;
        };
        if !(1..=12).contains(&month)
            || !(1..=31).contains(&day)
            || !(0..=23).contains(&hour)
            || !(0..=59).contains(&minute)
            || !(0..=60).contains(&second)
        {
            return 0;
        }
        // Howard Hinnant civil-from-days inverse (UTC days since 1970-01-01).
        let y = if month <= 2 { year - 1 } else { year };
        let era = y.div_euclid(400);
        let yoe = y.rem_euclid(400);
        let m = i64::from(month);
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe - 719_468;
        let secs = days * 86_400 + hour * 3_600 + minute * 60 + second;
        secs.saturating_mul(1_000)
    }

    fn copy_item_label_and_date(item_ref: SecKeychainItemRef) -> (Option<String>, i64) {
        let mut attrs = [
            SecKeychainAttribute {
                tag: SEC_LABEL_ITEM_ATTR,
                length: 0,
                data: ptr::null_mut(),
            },
            SecKeychainAttribute {
                tag: SEC_CREATION_DATE_ITEM_ATTR,
                length: 0,
                data: ptr::null_mut(),
            },
        ];
        let mut attr_list = SecKeychainAttributeList {
            count: 2,
            attr: attrs.as_mut_ptr(),
        };
        // SAFETY: `attr_list` points to the 2-element stack array `attrs`.
        let status = unsafe {
            SecKeychainItemCopyContent(
                item_ref,
                ptr::null_mut(),
                &raw mut attr_list,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if status != ERR_SEC_SUCCESS {
            return (None, 0);
        }

        let mut label = None;
        let mut creation_ms = 0;

        if !attrs[0].data.is_null() && attrs[0].length > 0 {
            let len = usize::try_from(attrs[0].length).unwrap_or(0);
            // SAFETY: `SecKeychainItemCopyContent` populated `attrs[0].data` with `len` bytes.
            let bytes = unsafe { std::slice::from_raw_parts(attrs[0].data.cast::<u8>(), len) };
            let text = String::from_utf8_lossy(bytes)
                .trim_end_matches('\0')
                .to_string();
            if !text.is_empty() {
                label = Some(text);
            }
        }
        if !attrs[1].data.is_null() && attrs[1].length > 0 {
            let len = usize::try_from(attrs[1].length).unwrap_or(0);
            // SAFETY: `SecKeychainItemCopyContent` populated `attrs[1].data` with `len` bytes.
            let bytes = unsafe { std::slice::from_raw_parts(attrs[1].data.cast::<u8>(), len) };
            creation_ms = parse_keychain_creation_date(bytes);
        }

        // SAFETY: Releases memory allocated by `SecKeychainItemCopyContent`.
        unsafe {
            let _ = SecKeychainItemFreeContent(&raw mut attr_list, ptr::null_mut());
        }
        (label, creation_ms)
    }

    fn certificate_alias_and_date(cert_ref: SecCertificateRef) -> (String, i64) {
        let (label, creation_ms) = copy_item_label_and_date(cert_ref);
        if let Some(alias) = label {
            return (alias, creation_ms);
        }
        // SAFETY: `cert_ref` is a valid `SecCertificateRef`.
        let summary_raw = unsafe { SecCertificateCopySubjectSummary(cert_ref) };
        if let Some(summary) = RetainedCf::from_owned(summary_raw.cast())
            && let Some(text) = cf_string_to_rust(summary.as_ptr().cast())
            && !text.is_empty()
        {
            return (text, creation_ms);
        }
        let mut common_name: CFStringRef = ptr::null();
        // SAFETY: `cert_ref` is a valid `SecCertificateRef`; `common_name` is a valid out-pointer.
        let status = unsafe { SecCertificateCopyCommonName(cert_ref, &raw mut common_name) };
        if status == ERR_SEC_SUCCESS
            && let Some(cn) = RetainedCf::from_owned(common_name.cast())
            && let Some(text) = cf_string_to_rust(cn.as_ptr().cast())
            && !text.is_empty()
        {
            return (text, creation_ms);
        }
        (String::new(), creation_ms)
    }

    fn certificate_der(cert_ref: SecCertificateRef) -> Option<Vec<u8>> {
        // SAFETY: `cert_ref` is a valid `SecCertificateRef`.
        let data_raw = unsafe { SecCertificateCopyData(cert_ref) };
        let data = RetainedCf::from_owned(data_raw.cast())?;
        cf_data_to_vec(data.as_ptr().cast())
    }

    fn flatten_trust_settings(trust_array: CFArrayRef) -> Vec<Option<String>> {
        let mut tokens = Vec::new();
        if trust_array.is_null() {
            return tokens;
        }
        // SAFETY: `trust_array` is a valid `CFArrayRef` of `CFDictionaryRef`.
        let count = unsafe { CFArrayGetCount(trust_array) };
        // SAFETY: CoreFoundation type ID queries are thread-safe.
        let string_tid = unsafe { CFStringGetTypeID() };
        // SAFETY: CoreFoundation type ID queries are thread-safe.
        let number_tid = unsafe { CFNumberGetTypeID() };
        // SAFETY: Security framework type ID query is thread-safe.
        let policy_tid = unsafe { SecPolicyGetTypeID() };

        for index in 0..count {
            // SAFETY: `index < count`.
            let dict_ptr = unsafe { CFArrayGetValueAtIndex(trust_array, index) };
            if dict_ptr.is_null() {
                continue;
            }
            let dict: CFDictionaryRef = dict_ptr.cast();
            // SAFETY: `dict` is a valid `CFDictionaryRef`.
            let entry_count = unsafe { CFDictionaryGetCount(dict) };
            let entry_len = usize::try_from(entry_count).unwrap_or(0);
            if entry_len > 0 {
                let mut keys = vec![ptr::null::<c_void>(); entry_len];
                let mut values = vec![ptr::null::<c_void>(); entry_len];
                // SAFETY: `keys` and `values` have capacity `entry_len`.
                unsafe {
                    CFDictionaryGetKeysAndValues(dict, keys.as_mut_ptr(), values.as_mut_ptr());
                }
                for (key_ptr, val_ptr) in keys.into_iter().zip(values) {
                    if key_ptr.is_null() || val_ptr.is_null() {
                        continue;
                    }
                    // SAFETY: `key_ptr` is a valid CFTypeRef from `dict`.
                    if unsafe { CFGetTypeID(key_ptr) } != string_tid {
                        continue;
                    }
                    let Some(key_str) = cf_string_to_rust(key_ptr.cast()) else {
                        continue;
                    };
                    // SAFETY: `val_ptr` is a valid CFTypeRef from `dict`.
                    let val_tid = unsafe { CFGetTypeID(val_ptr) };
                    if key_str == "kSecTrustSettingsPolicy" && val_tid == policy_tid {
                        // SAFETY: `val_ptr` has `SecPolicyGetTypeID()`.
                        let props_raw = unsafe { SecPolicyCopyProperties(val_ptr.cast_mut()) };
                        if let Some(props) = RetainedCf::from_owned(props_raw.cast()) {
                            // SAFETY: `kSecPolicyOid` is a valid Security framework CFStringRef constant.
                            let oid_ptr = unsafe {
                                CFDictionaryGetValue(props.as_ptr().cast(), kSecPolicyOid.cast())
                            };
                            if !oid_ptr.is_null()
                                && let Some(oid_str) = cf_string_to_rust(oid_ptr.cast())
                            {
                                tokens.push(Some("SecPolicyOid".to_string()));
                                tokens.push(Some(oid_str));
                            }
                        }
                    } else if val_tid == number_tid {
                        let mut num32: i32 = 0;
                        // SAFETY: `val_ptr` is a `CFNumberRef`.
                        let ok32 = unsafe {
                            CFNumberGetValue(
                                val_ptr.cast::<core_foundation_sys::number::__CFNumber>(),
                                kCFNumberSInt32Type,
                                (&raw mut num32).cast(),
                            )
                        };
                        if ok32 {
                            tokens.push(Some(key_str));
                            tokens.push(Some(num32.to_string()));
                        } else {
                            let mut num64: i64 = 0;
                            // SAFETY: `val_ptr` is a `CFNumberRef`.
                            let ok64 = unsafe {
                                CFNumberGetValue(
                                    val_ptr.cast::<core_foundation_sys::number::__CFNumber>(),
                                    kCFNumberSInt64Type,
                                    (&raw mut num64).cast(),
                                )
                            };
                            if ok64 {
                                tokens.push(Some(key_str));
                                tokens.push(Some(num64.to_string()));
                            }
                        }
                    } else if val_tid == string_tid
                        && let Some(val_str) = cf_string_to_rust(val_ptr.cast())
                    {
                        tokens.push(Some(key_str));
                        tokens.push(Some(val_str));
                    }
                }
            }
            // Java's KeychainStore.createTrustedCertEntry flushes the current dictionary on null.
            tokens.push(None);
        }
        tokens
    }

    fn query_trust_settings(
        cert_ref: SecCertificateRef,
        domains: &[u32],
    ) -> Option<Vec<Option<String>>> {
        for &domain in domains {
            let mut trust_array: CFArrayRef = ptr::null();
            // SAFETY: `cert_ref` is valid; `trust_array` receives a newly created CFArray on success.
            let status = unsafe {
                SecTrustSettingsCopyTrustSettings(cert_ref, domain, &raw mut trust_array)
            };
            if status == ERR_SEC_SUCCESS {
                let owned = RetainedCf::from_owned(trust_array.cast());
                let tokens = owned
                    .as_ref()
                    .map_or_else(Vec::new, |arr| flatten_trust_settings(arr.as_ptr().cast()));
                return Some(tokens);
            }
        }
        None
    }

    fn query_sec_items(sec_class: CFStringRef, search_list: Option<CFArrayRef>) -> Vec<RetainedCf> {
        let mut keys: Vec<*const c_void> = Vec::with_capacity(4);
        let mut values: Vec<*const c_void> = Vec::with_capacity(4);
        // SAFETY: Security and CoreFoundation static constants are valid non-null pointers.
        unsafe {
            keys.push(kSecClass.cast());
            values.push(sec_class.cast());
            keys.push(kSecMatchLimit.cast());
            values.push(kSecMatchLimitAll.cast());
            keys.push(kSecReturnRef.cast());
            values.push(kCFBooleanTrue.cast());
            if let Some(list) = search_list {
                keys.push(kSecMatchSearchList.cast());
                values.push(list.cast());
            }
        }
        let Ok(num_values) = CFIndex::try_from(keys.len()) else {
            return Vec::new();
        };
        // SAFETY: `keys` and `values` contain `num_values` valid CFTypeRef pointers.
        let dict_raw = unsafe {
            CFDictionaryCreate(
                kCFAllocatorDefault,
                keys.as_ptr(),
                values.as_ptr(),
                num_values,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            )
        };
        let Some(query) = RetainedCf::from_owned(dict_raw.cast()) else {
            return Vec::new();
        };

        let mut result: CFTypeRef = ptr::null();
        // SAFETY: `query` is a valid CFDictionaryRef; `result` receives a CFArrayRef on success.
        let status = unsafe { SecItemCopyMatching(query.as_ptr().cast(), &raw mut result) };
        if status != ERR_SEC_SUCCESS || result.is_null() {
            return Vec::new();
        }
        let Some(array) = RetainedCf::from_owned(result) else {
            return Vec::new();
        };
        // SAFETY: With `kSecMatchLimitAll`, `SecItemCopyMatching` returns a `CFArrayRef`.
        let count = unsafe { CFArrayGetCount(array.as_ptr().cast()) };
        let mut items = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
        for index in 0..count {
            // SAFETY: `index < count`.
            let item_ptr = unsafe { CFArrayGetValueAtIndex(array.as_ptr().cast(), index) };
            if let Some(retained) = RetainedCf::from_borrowed(item_ptr) {
                items.push(retained);
            }
        }
        items
    }

    fn copy_trust_domain_certs(domain: u32) -> Vec<RetainedCf> {
        let mut array_raw: CFArrayRef = ptr::null();
        // SAFETY: `array_raw` receives a retained CFArrayRef of SecCertificateRefs on success.
        let status = unsafe { SecTrustSettingsCopyCertificates(domain, &raw mut array_raw) };
        if status != ERR_SEC_SUCCESS || array_raw.is_null() {
            return Vec::new();
        }
        let Some(array) = RetainedCf::from_owned(array_raw.cast()) else {
            return Vec::new();
        };
        // SAFETY: `array` is a valid `CFArrayRef`.
        let count = unsafe { CFArrayGetCount(array.as_ptr().cast()) };
        let mut certs = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
        for index in 0..count {
            // SAFETY: `index < count`.
            let ptr = unsafe { CFArrayGetValueAtIndex(array.as_ptr().cast(), index) };
            if let Some(retained) = RetainedCf::from_borrowed(ptr) {
                certs.push(retained);
            }
        }
        certs
    }

    fn build_certificate_chain(leaf: &RetainedCf) -> Vec<RetainedCf> {
        // SAFETY: `SecPolicyCreateBasicX509` allocates a new basic X.509 policy reference.
        let policy_raw = unsafe { SecPolicyCreateBasicX509() };
        let Some(policy) = RetainedCf::from_owned(policy_raw.cast()) else {
            return vec![leaf.retain_clone()];
        };
        let mut trust_raw: SecTrustRef = ptr::null_mut();
        // SAFETY: `leaf` and `policy` are valid CF references.
        let status = unsafe {
            SecTrustCreateWithCertificates(leaf.as_ptr(), policy.as_ptr(), &raw mut trust_raw)
        };
        if status != ERR_SEC_SUCCESS {
            return vec![leaf.retain_clone()];
        }
        let Some(trust) = RetainedCf::from_owned(trust_raw.cast()) else {
            return vec![leaf.retain_clone()];
        };
        let mut eval_error: CFErrorRef = ptr::null_mut();
        // SAFETY: Evaluates trust to populate the certificate chain; ignore trust outcome.
        let _ =
            unsafe { SecTrustEvaluateWithError(trust.as_ptr().cast_mut(), &raw mut eval_error) };
        let _ = RetainedCf::from_owned(eval_error.cast());

        // SAFETY: Returns an owned `CFArrayRef` of `SecCertificateRef`s on macOS 12+.
        let chain_raw = unsafe { SecTrustCopyCertificateChain(trust.as_ptr().cast_mut()) };
        let Some(chain_array) = RetainedCf::from_owned(chain_raw.cast()) else {
            return vec![leaf.retain_clone()];
        };
        // SAFETY: `chain_array` is a valid `CFArrayRef`.
        let count = unsafe { CFArrayGetCount(chain_array.as_ptr().cast()) };
        if count <= 0 {
            return vec![leaf.retain_clone()];
        }
        let mut chain = Vec::with_capacity(usize::try_from(count).unwrap_or(1));
        for index in 0..count {
            // SAFETY: `index < count`.
            let cert_ptr = unsafe { CFArrayGetValueAtIndex(chain_array.as_ptr().cast(), index) };
            if let Some(retained) = RetainedCf::from_borrowed(cert_ptr) {
                chain.push(retained);
            }
        }
        if chain.is_empty() {
            chain.push(leaf.retain_clone());
        }
        chain
    }

    #[expect(clippy::too_many_lines)]
    pub(super) fn scan_keychain(store_name: Option<&str>) -> ScanResults {
        let is_root = matches!(store_name, Some("ROOT"));
        let mut results = ScanResults {
            trusted_certs: Vec::new(),
            key_entries: Vec::new(),
        };

        if is_root {
            let mut candidates = Vec::new();
            let mut root_kc_raw: SecKeychainRef = ptr::null_mut();
            // SAFETY: `SYSTEM_ROOT_KEYCHAIN_PATH` is a NUL-terminated C string.
            let open_status = unsafe {
                SecKeychainOpen(SYSTEM_ROOT_KEYCHAIN_PATH.as_ptr(), &raw mut root_kc_raw)
            };
            if open_status == ERR_SEC_SUCCESS
                && let Some(root_kc) = RetainedCf::from_owned(root_kc_raw.cast())
            {
                let mut kc_values = [root_kc.as_ptr()];
                // SAFETY: `kc_values` is a 1-element array of valid CFTypeRef.
                let search_list_raw = unsafe {
                    CFArrayCreate(
                        kCFAllocatorDefault,
                        kc_values.as_mut_ptr(),
                        1,
                        &raw const kCFTypeArrayCallBacks,
                    )
                };
                if let Some(search_list) = RetainedCf::from_owned(search_list_raw.cast()) {
                    // SAFETY: `kSecClassCertificate` is a static Security framework constant.
                    let cert_class = unsafe { kSecClassCertificate };
                    candidates.extend(query_sec_items(
                        cert_class,
                        Some(search_list.as_ptr().cast()),
                    ));
                }
            }
            candidates.extend(copy_trust_domain_certs(TRUST_DOMAIN_USER));
            candidates.extend(copy_trust_domain_certs(TRUST_DOMAIN_ADMIN));

            let mut seen_ders: HashSet<Vec<u8>> = HashSet::new();
            let domains = [TRUST_DOMAIN_USER, TRUST_DOMAIN_ADMIN, TRUST_DOMAIN_SYSTEM];
            for cert in candidates {
                let cert_ptr = cert.as_ptr().cast_mut();
                let Some(trust_tokens) = query_trust_settings(cert_ptr, &domains) else {
                    continue;
                };
                let Some(der) = certificate_der(cert_ptr) else {
                    continue;
                };
                if !seen_ders.insert(der.clone()) {
                    continue;
                }
                let (alias, creation_ms) = certificate_alias_and_date(cert_ptr);
                results.trusted_certs.push(ScannedTrustedCert {
                    alias,
                    trust_tokens,
                    cert_ref: cert,
                    creation_ms,
                    der,
                });
            }
            return results;
        }

        // USER store (default for JDK <= 21 and KeychainStore$USER on JDK 25)
        // SAFETY: `kSecClassCertificate` is a static Security framework constant.
        let cert_class = unsafe { kSecClassCertificate };
        let user_certs = query_sec_items(cert_class, None);
        let mut seen_ders: HashSet<Vec<u8>> = HashSet::new();
        let user_domains = [TRUST_DOMAIN_USER, TRUST_DOMAIN_ADMIN];
        for cert in user_certs {
            let cert_ptr = cert.as_ptr().cast_mut();
            let Some(trust_tokens) = query_trust_settings(cert_ptr, &user_domains) else {
                continue;
            };
            let Some(der) = certificate_der(cert_ptr) else {
                continue;
            };
            if !seen_ders.insert(der.clone()) {
                continue;
            }
            let (alias, creation_ms) = certificate_alias_and_date(cert_ptr);
            results.trusted_certs.push(ScannedTrustedCert {
                alias,
                trust_tokens,
                cert_ref: cert,
                creation_ms,
                der,
            });
        }

        // Identities (private keys with associated certificates)
        // SAFETY: `kSecClassIdentity` is a static Security framework constant.
        let identity_class = unsafe { kSecClassIdentity };
        let identities = query_sec_items(identity_class, None);
        for identity in identities {
            let mut leaf_raw: SecCertificateRef = ptr::null_mut();
            let mut key_raw: SecKeyRef = ptr::null_mut();
            // SAFETY: `identity` is a valid `SecIdentityRef`.
            let cert_status = unsafe {
                SecIdentityCopyCertificate(identity.as_ptr().cast_mut(), &raw mut leaf_raw)
            };
            if cert_status != ERR_SEC_SUCCESS {
                continue;
            }
            let Some(leaf) = RetainedCf::from_owned(leaf_raw.cast()) else {
                continue;
            };
            // SAFETY: `identity` is a valid `SecIdentityRef`.
            let key_status = unsafe {
                SecIdentityCopyPrivateKey(identity.as_ptr().cast_mut(), &raw mut key_raw)
            };
            if key_status != ERR_SEC_SUCCESS {
                continue;
            }
            let Some(key_ref) = RetainedCf::from_owned(key_raw.cast()) else {
                continue;
            };
            let (alias, creation_ms) = certificate_alias_and_date(leaf.as_ptr().cast_mut());
            let chain = build_certificate_chain(&leaf);
            let mut chain_refs = Vec::with_capacity(chain.len());
            let mut chain_ders = Vec::with_capacity(chain.len());
            for cert in chain {
                if let Some(der) = certificate_der(cert.as_ptr().cast_mut()) {
                    chain_refs.push(cert);
                    chain_ders.push(der);
                }
            }
            if chain_ders.is_empty() {
                continue;
            }
            results.key_entries.push(ScannedKeyEntry {
                alias,
                creation_ms,
                key_ref,
                chain_refs,
                chain_ders,
            });
        }

        results
    }

    pub(super) fn export_key_pkcs12(
        item: &RetainedCf,
        password: Option<&[u16]>,
    ) -> Option<Vec<u8>> {
        let passphrase_cf = password.and_then(create_cf_string_from_utf16);
        let params = SecItemImportExportKeyParameters {
            version: 0,
            flags: 0,
            passphrase: passphrase_cf
                .as_ref()
                .map_or(ptr::null(), RetainedCf::as_ptr),
            alert_title: ptr::null(),
            alert_prompt: ptr::null(),
            access_ref: ptr::null(),
            key_usage: ptr::null(),
            key_attributes: ptr::null(),
        };
        let mut exported_raw: CFDataRef = ptr::null();
        // SAFETY: `item` and `params` are valid for the duration of `SecItemExport`.
        let status = unsafe {
            SecItemExport(
                item.as_ptr(),
                SEC_FORMAT_PKCS12,
                0,
                &raw const params,
                &raw mut exported_raw,
            )
        };
        if status != ERR_SEC_SUCCESS {
            return None;
        }
        let exported = RetainedCf::from_owned(exported_raw.cast())?;
        cf_data_to_vec(exported.as_ptr().cast())
    }

    pub(super) fn add_item(
        alias: &str,
        is_certificate: bool,
        data: &[u8],
        password: Option<&[u16]>,
    ) -> Option<RetainedCf> {
        let mut keychain_raw: SecKeychainRef = ptr::null_mut();
        // SAFETY: Retrieves the user's default keychain.
        let kc_status = unsafe { SecKeychainCopyDefault(&raw mut keychain_raw) };
        if kc_status != ERR_SEC_SUCCESS {
            return None;
        }
        let keychain = RetainedCf::from_owned(keychain_raw.cast())?;
        let cf_data = create_cf_data(data)?;

        let mut input_format = if is_certificate {
            SEC_FORMAT_X509_CERT
        } else {
            SEC_FORMAT_WRAPPED_PKCS8
        };
        let mut item_type = if is_certificate {
            SEC_ITEM_TYPE_CERTIFICATE
        } else {
            SEC_ITEM_TYPE_PRIVATE_KEY
        };
        let passphrase_cf = if is_certificate {
            None
        } else {
            password.and_then(create_cf_string_from_utf16)
        };
        let params = SecItemImportExportKeyParameters {
            version: 0,
            flags: 0,
            passphrase: passphrase_cf
                .as_ref()
                .map_or(ptr::null(), RetainedCf::as_ptr),
            alert_title: ptr::null(),
            alert_prompt: ptr::null(),
            access_ref: ptr::null(),
            key_usage: ptr::null(),
            key_attributes: ptr::null(),
        };
        let params_ptr = if is_certificate {
            ptr::null()
        } else {
            &raw const params
        };

        let mut out_items_raw: CFArrayRef = ptr::null();
        // SAFETY: All pointers remain valid for the duration of `SecItemImport`.
        let status = unsafe {
            SecItemImport(
                cf_data.as_ptr().cast(),
                ptr::null(),
                &raw mut input_format,
                &raw mut item_type,
                0,
                params_ptr,
                keychain.as_ptr().cast_mut(),
                &raw mut out_items_raw,
            )
        };
        if status != ERR_SEC_SUCCESS {
            return None;
        }
        let out_items = RetainedCf::from_owned(out_items_raw.cast())?;
        // SAFETY: `out_items` is a valid `CFArrayRef`.
        if unsafe { CFArrayGetCount(out_items.as_ptr().cast()) } <= 0 {
            return None;
        }
        // SAFETY: Index 0 is in bounds.
        let item_ptr = unsafe { CFArrayGetValueAtIndex(out_items.as_ptr().cast(), 0) };
        let item = RetainedCf::from_borrowed(item_ptr)?;

        if !alias.is_empty() {
            let mut label_bytes = alias.as_bytes().to_vec();
            if let Ok(len) = u32::try_from(label_bytes.len()) {
                let mut attr = SecKeychainAttribute {
                    tag: SEC_LABEL_ITEM_ATTR,
                    length: len,
                    data: label_bytes.as_mut_ptr().cast(),
                };
                let attr_list = SecKeychainAttributeList {
                    count: 1,
                    attr: &raw mut attr,
                };
                // SAFETY: Sets the label attribute on the newly imported keychain item.
                unsafe {
                    let _ = SecKeychainItemModifyContent(
                        item.as_ptr().cast_mut(),
                        &raw const attr_list,
                        0,
                        ptr::null(),
                    );
                }
            }
        }
        Some(item)
    }

    pub(super) fn delete_item(item: &RetainedCf) -> OSStatus {
        // SAFETY: `item` is a valid retained `SecKeychainItemRef`.
        unsafe { SecKeychainItemDelete(item.as_ptr().cast_mut()) }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn setting(key: &str, value: &RetainedCf) -> RetainedCf {
            let key = create_cf_string_from_utf16(&key.encode_utf16().collect::<Vec<_>>())
                .expect("setting key");
            let keys = [key.as_ptr()];
            let values = [value.as_ptr()];
            // SAFETY: both pointers supply one live CF object, retained by the callbacks.
            let dict = unsafe {
                CFDictionaryCreate(
                    kCFAllocatorDefault,
                    keys.as_ptr().cast_mut(),
                    values.as_ptr().cast_mut(),
                    1,
                    &raw const kCFTypeDictionaryKeyCallBacks,
                    &raw const kCFTypeDictionaryValueCallBacks,
                )
            };
            RetainedCf::from_owned(dict.cast()).expect("trust setting")
        }

        #[test]
        fn trust_settings_preserve_policy_numbers_strings_and_entry_boundaries() {
            use core_foundation_sys::number::CFNumberCreate;

            // SAFETY: this creates an owned policy without accessing a keychain.
            let policy = RetainedCf::from_owned(unsafe { SecPolicyCreateBasicX509() }.cast())
                .expect("X.509 policy");
            let number = |value: i64| {
                // SAFETY: value is a live signed 64-bit integer of the declared CF number type.
                RetainedCf::from_owned(
                    unsafe {
                        CFNumberCreate(
                            kCFAllocatorDefault,
                            kCFNumberSInt64Type,
                            (&raw const value).cast(),
                        )
                    }
                    .cast(),
                )
                .expect("number")
            };
            let host =
                create_cf_string_from_utf16(&"münchen.example".encode_utf16().collect::<Vec<_>>())
                    .expect("policy string");
            let settings = [
                setting("kSecTrustSettingsPolicy", &policy),
                setting("kSecTrustSettingsResult", &number(2)),
                setting("kSecTrustSettingsKeyUsage", &number(4_294_967_295)),
                setting("kSecTrustSettingsPolicyString", &host),
            ];
            let values = settings.each_ref().map(RetainedCf::as_ptr);
            // SAFETY: all four dictionaries live through the call and the array retains them.
            let array = unsafe {
                CFArrayCreate(
                    kCFAllocatorDefault,
                    values.as_ptr().cast_mut(),
                    CFIndex::try_from(values.len()).expect("array length"),
                    &raw const kCFTypeArrayCallBacks,
                )
            };
            let array = RetainedCf::from_owned(array.cast()).expect("trust settings array");
            let tokens = flatten_trust_settings(array.as_ptr().cast());
            let tokens: Vec<_> = tokens.iter().map(Option::as_deref).collect();
            assert_eq!(
                tokens,
                [
                    Some("SecPolicyOid"),
                    Some("1.2.840.113635.100.1.2"),
                    None,
                    Some("kSecTrustSettingsResult"),
                    Some("2"),
                    None,
                    Some("kSecTrustSettingsKeyUsage"),
                    Some("4294967295"),
                    None,
                    Some("kSecTrustSettingsPolicyString"),
                    Some("münchen.example"),
                    None,
                ]
            );
        }

        #[test]
        fn keychain_creation_date_uses_utc_milliseconds() {
            assert_eq!(
                parse_keychain_creation_date(b"20000229123456Z\0unused"),
                951_827_696_000
            );
            assert_eq!(parse_keychain_creation_date(b"19691231235959Z"), -1000);
            for invalid in [
                b"".as_slice(),
                b"bad-date-value",
                b"20241301120000",
                b"20240101246000",
                &[0xff; 14],
            ] {
                assert_eq!(parse_keychain_creation_date(invalid), 0);
            }
        }
    }
}

struct KeychainState {
    handles: Mutex<HashMap<i64, security_ffi::RetainedCf>>,
    next_handle: AtomicI64,
}

impl fmt::Debug for KeychainState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self
            .handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("KeychainState")
            .field("handle_count", &count)
            .field("next_handle", &self.next_handle.load(Ordering::Relaxed))
            .finish()
    }
}

impl Default for KeychainState {
    fn default() -> Self {
        Self {
            handles: Mutex::new(HashMap::new()),
            next_handle: AtomicI64::new(1),
        }
    }
}

impl KeychainState {
    fn insert(&self, cf: security_ffi::RetainedCf) -> i64 {
        let handle = self.next_handle.fetch_add(1, Ordering::Relaxed);
        self.handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(handle, cf);
        handle
    }

    fn get_cloned(&self, handle: i64) -> Option<security_ffi::RetainedCf> {
        if handle <= 0 {
            return None;
        }
        self.handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&handle)
            .map(security_ffi::RetainedCf::retain_clone)
    }

    fn remove(&self, handle: i64) {
        if handle > 0 {
            self.handles
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&handle);
        }
    }
}

fn state<T: Thread + 'static>(thread: &T) -> Result<Arc<KeychainState>> {
    thread
        .vm()?
        .resource_manager()
        .get_or_init(KeychainState::default)
}

fn bytes_to_signed(bytes: &[u8]) -> Vec<i8> {
    bytes.iter().map(|&byte| byte.cast_signed()).collect()
}

fn signed_to_bytes(bytes: &[i8]) -> Vec<u8> {
    bytes.iter().map(|&byte| byte.cast_unsigned()).collect()
}

#[expect(clippy::too_many_lines)]
async fn scan_keychain_impl<T: Thread + 'static>(
    thread: Arc<T>,
    receiver: Value,
    store_name: Option<String>,
) -> Result<Option<Value>> {
    if receiver.is_null() {
        return Ok(None);
    }
    let keychain = state(thread.as_ref())?;
    let scanned = security_ffi::scan_keychain(store_name.as_deref());

    let vm = thread.vm()?;
    let base_class = thread.class("apple/security/KeychainStore").await?;
    let trusted_cert_method_with_trust = base_class.method(
        "createTrustedCertEntry",
        "(Ljava/lang/String;Ljava/util/List;JJ[B)V",
    );
    let trusted_cert_method_legacy = if trusted_cert_method_with_trust.is_none() {
        base_class.method("createTrustedCertEntry", "(Ljava/lang/String;JJ[B)V")
    } else {
        None
    };

    if trusted_cert_method_with_trust.is_some() || trusted_cert_method_legacy.is_some() {
        let array_list_class = thread.class("java/util/ArrayList").await?;
        let array_list_add = array_list_class.try_get_method("add", "(Ljava/lang/Object;)Z")?;

        for entry in scanned.trusted_certs {
            let cert_handle = keychain.insert(entry.cert_ref);
            let alias = entry.alias.to_object(&thread).await?;
            let der_value = Value::try_new_object_async(
                vm.garbage_collector(),
                Reference::from(bytes_to_signed(&entry.der)),
            )
            .await?;

            if let Some(method) = &trusted_cert_method_with_trust {
                let trust_list = thread.object("java/util/ArrayList", "", &[]).await?;
                for token in entry.trust_tokens {
                    let elem = match token {
                        Some(text) => text.to_object(&thread).await?,
                        None => Value::Object(None),
                    };
                    let _ = thread
                        .execute(
                            &array_list_class,
                            &array_list_add,
                            &[trust_list.clone(), elem],
                        )
                        .await?;
                }
                let _ = thread
                    .execute(
                        &base_class,
                        method,
                        &[
                            receiver.clone(),
                            alias,
                            trust_list,
                            Value::Long(cert_handle),
                            Value::Long(entry.creation_ms),
                            der_value,
                        ],
                    )
                    .await?;
            } else if let Some(method) = &trusted_cert_method_legacy {
                let _ = thread
                    .execute(
                        &base_class,
                        method,
                        &[
                            receiver.clone(),
                            alias,
                            Value::Long(cert_handle),
                            Value::Long(entry.creation_ms),
                            der_value,
                        ],
                    )
                    .await?;
            }
        }
    }

    if !scanned.key_entries.is_empty()
        && let Some(key_method) =
            base_class.method("createKeyEntry", "(Ljava/lang/String;JJ[J[[B)V")
    {
        let byte_2d_class = thread.class("[[B").await?;
        for entry in scanned.key_entries {
            let key_handle = keychain.insert(entry.key_ref);
            let chain_handles: Vec<i64> = entry
                .chain_refs
                .into_iter()
                .map(|cert| keychain.insert(cert))
                .collect();
            let chain_handles_val =
                Value::try_new_object_async(vm.garbage_collector(), Reference::from(chain_handles))
                    .await?;

            let mut der_elements = Vec::with_capacity(entry.chain_ders.len());
            for der in entry.chain_ders {
                let der_arr = Value::try_new_object_async(
                    vm.garbage_collector(),
                    Reference::from(bytes_to_signed(&der)),
                )
                .await?;
                der_elements.push(der_arr);
            }
            let der_2d_ref = Reference::try_from((byte_2d_class.clone(), der_elements))?;
            let der_2d_val =
                Value::try_new_object_async(vm.garbage_collector(), der_2d_ref).await?;
            let alias = entry.alias.to_object(&thread).await?;

            let _ = thread
                .execute(
                    &base_class,
                    &key_method,
                    &[
                        receiver.clone(),
                        alias,
                        Value::Long(entry.creation_ms),
                        Value::Long(key_handle),
                        chain_handles_val,
                        der_2d_val,
                    ],
                )
                .await?;
        }
    }

    Ok(None)
}

#[intrinsic_method(
    "apple/security/KeychainStore._addItemToKeychain(Ljava/lang/String;Z[B[C)J",
    Any
)]
pub fn add_item_to_keychain<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let password = Value::Object(parameters.pop_reference()?);
    let data = Value::Object(parameters.pop_reference()?);
    let certificate = parameters.pop_bool()?;
    let alias = Value::Object(parameters.pop_reference()?);
    let _receiver = parameters.pop().ok();

    let alias_str = if alias.is_null() {
        String::new()
    } else {
        alias.as_string()?
    };
    if data.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let raw_data = signed_to_bytes(&data.as_byte_vec_ref()?);
    let password_chars = if password.is_null() {
        None
    } else {
        Some(password.as_char_vec_ref()?.to_vec())
    };
    let Some(item) = security_ffi::add_item(
        &alias_str,
        certificate,
        &raw_data,
        password_chars.as_deref(),
    ) else {
        return Ok(Some(Value::Long(0)));
    };
    let handle = state(thread.as_ref())?.insert(item);
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("apple/security/KeychainStore._getEncodedKeyData(J[C)[B", Any)]
pub async fn get_encoded_key_data<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let export_password = Value::Object(parameters.pop_reference()?);
    let handle = parameters.pop_long()?;
    let _receiver = parameters.pop().ok();

    let Some(item) = state(thread.as_ref())?.get_cloned(handle) else {
        return Ok(Some(Value::Object(None)));
    };
    let password_chars = if export_password.is_null() {
        None
    } else {
        Some(export_password.as_char_vec_ref()?.to_vec())
    };
    let Some(exported) = security_ffi::export_key_pkcs12(&item, password_chars.as_deref()) else {
        return Ok(Some(Value::Object(None)));
    };
    let vm = thread.vm()?;
    Ok(Some(
        Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(bytes_to_signed(&exported)),
        )
        .await?,
    ))
}

#[intrinsic_method("apple/security/KeychainStore._releaseKeychainItemRef(J)V", Any)]
pub fn release_keychain_item_ref<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let _receiver = parameters.pop().ok();
    state(thread.as_ref())?.remove(handle);
    Ok(None)
}

#[intrinsic_method("apple/security/KeychainStore._removeItemFromKeychain(J)I", Any)]
pub fn remove_item_from_keychain<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let _receiver = parameters.pop().ok();
    let Some(item) = state(thread.as_ref())?.get_cloned(handle) else {
        return Ok(Some(Value::Int(security_ffi::ERR_SEC_ITEM_NOT_FOUND)));
    };
    // Do not remove `handle` from `KeychainState` here; Java calls `_releaseKeychainItemRef` next.
    let status = security_ffi::delete_item(&item);
    Ok(Some(Value::Int(status)))
}

#[intrinsic_method(
    "apple/security/KeychainStore._scanKeychain()V",
    LessThanOrEqual(JAVA_21)
)]
pub async fn scan_keychain_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let receiver = parameters.pop().unwrap_or(Value::Object(None));
    scan_keychain_impl(thread, receiver, None).await
}

#[intrinsic_method(
    "apple/security/KeychainStore._scanKeychain(Ljava/lang/String;)V",
    GreaterThan(JAVA_21)
)]
pub async fn scan_keychain_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let store_name_val = Value::Object(parameters.pop_reference()?);
    let receiver = parameters.pop().unwrap_or(Value::Object(None));
    let store_name = if store_name_val.is_null() {
        None
    } else {
        Some(store_name_val.as_string()?)
    };
    scan_keychain_impl(thread, receiver, store_name).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_invalid_handle_safety() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let encoded = get_encoded_key_data(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(999_999),
                Value::Object(None),
            ]),
        )
        .await?
        .expect("result");
        assert!(encoded.is_null());

        let status = remove_item_from_keychain(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Long(999_999)]),
        )?;
        assert_eq!(
            status,
            Some(Value::Int(security_ffi::ERR_SEC_ITEM_NOT_FOUND))
        );

        let released = release_keychain_item_ref(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(999_999)]),
        )?;
        assert_eq!(released, None);
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_root_keychain_store_loads_system_roots_java25() -> Result<()> {
        // Verify full native Security.framework scan of macOS SystemRootCertificates.keychain.
        let scanned = security_ffi::scan_keychain(Some("ROOT"));
        assert_ne!(
            scanned.trusted_certs.len(),
            0,
            "expected macOS SystemRootCertificates.keychain to contain trusted roots"
        );
        for entry in &scanned.trusted_certs {
            assert_ne!(entry.alias, "");
            assert_eq!(entry.der.first(), Some(&0x30));
            if !entry.trust_tokens.is_empty() {
                assert_eq!(entry.trust_tokens.last(), Some(&None));
            }
        }

        // Feed a bounded sample of real system root certs through `KeychainStore$ROOT`
        // `createTrustedCertEntry` so debug-mode interpreter tests stay fast while exercising
        // full Java X.509 certificate parsing, trust-setting parsing, and KeyStore entry APIs.
        let (vm, thread) = crate::test::thread().await?;
        let root_store = vm
            .object("apple/security/KeychainStore$ROOT", "", &[] as &[Value])
            .await?;
        let sample_count = scanned.trusted_certs.len().min(3);
        let keychain = state(thread.as_ref())?;
        for entry in scanned.trusted_certs.into_iter().take(sample_count) {
            let cert_handle = keychain.insert(entry.cert_ref);
            let alias = entry.alias.to_object(&thread).await?;
            let der_value = Value::try_new_object_async(
                vm.garbage_collector(),
                Reference::from(bytes_to_signed(&entry.der)),
            )
            .await?;
            let trust_list = vm
                .object("java/util/ArrayList", "", &[] as &[Value])
                .await?;
            for token in entry.trust_tokens {
                let elem = match token {
                    Some(text) => text.to_object(&thread).await?,
                    None => Value::Object(None),
                };
                let _ = vm
                    .invoke(
                        "java/util/ArrayList",
                        "add(Ljava/lang/Object;)Z",
                        &[trust_list.clone(), elem],
                    )
                    .await?;
            }
            let _ = vm
                .invoke(
                    "apple/security/KeychainStore",
                    "createTrustedCertEntry(Ljava/lang/String;Ljava/util/List;JJ[B)V",
                    &[
                        root_store.clone(),
                        alias,
                        trust_list,
                        Value::Long(cert_handle),
                        Value::Long(entry.creation_ms),
                        der_value,
                    ],
                )
                .await?;
        }

        let size = vm
            .invoke(
                "apple/security/KeychainStore",
                "engineSize()I",
                std::slice::from_ref(&root_store),
            )
            .await?
            .expect("size")
            .as_i32()?;
        assert!(
            size > 0,
            "expected KeychainStore$ROOT to accept scanned system root certificates, got {size}"
        );

        let aliases = vm
            .invoke(
                "apple/security/KeychainStore",
                "engineAliases()Ljava/util/Enumeration;",
                std::slice::from_ref(&root_store),
            )
            .await?
            .expect("aliases");
        let aliases_class_name = aliases.as_object_ref()?.class().name().to_string();
        let first_alias = vm
            .invoke(
                aliases_class_name,
                "nextElement()Ljava/lang/Object;",
                &[aliases],
            )
            .await?
            .expect("first alias");

        let cert_entry = vm
            .invoke(
                "apple/security/KeychainStore",
                "engineIsCertificateEntry(Ljava/lang/String;)Z",
                &[root_store.clone(), first_alias.clone()],
            )
            .await?
            .expect("isCertificateEntry")
            .as_bool()?;
        assert!(cert_entry);

        let cert = vm
            .invoke(
                "apple/security/KeychainStore",
                "engineGetCertificate(Ljava/lang/String;)Ljava/security/cert/Certificate;",
                &[root_store, first_alias],
            )
            .await?
            .expect("cert");
        assert!(!cert.is_null());
        Ok(())
    }

    #[tokio::test]
    async fn test_user_keychain_store_readonly_scan_java25() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let user_store = vm
            .object("apple/security/KeychainStore$USER", "", &[] as &[Value])
            .await?;
        // Load twice to verify reloading cleanly releases prior handles.
        for _ in 0..2 {
            let _ = vm
                .invoke(
                    "apple/security/KeychainStore",
                    "engineLoad(Ljava/io/InputStream;[C)V",
                    &[user_store.clone(), Value::Object(None), Value::Object(None)],
                )
                .await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_keychain_store_readonly_scan_java21() -> Result<()> {
        let (vm, _thread) = crate::test::java21_thread().await?;
        let store = vm
            .object("apple/security/KeychainStore", "", &[] as &[Value])
            .await?;
        let _ = vm
            .invoke(
                "apple/security/KeychainStore",
                "engineLoad(Ljava/io/InputStream;[C)V",
                &[store, Value::Object(None), Value::Object(None)],
            )
            .await?;
        Ok(())
    }
}
