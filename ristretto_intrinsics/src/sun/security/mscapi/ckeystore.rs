use crate::sun::security::mscapi::blob::build_rsa_private_key_blob;
use crate::sun::security::mscapi::ffi::{
    handle_from_jlong, hresult_message, jlong_from_handle, last_error_message, new_byte_array,
    signed_to_bytes, throw_exception, to_wide_null,
};
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::{JAVA_11, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::ptr;
use std::sync::Arc;
use windows_sys::Win32::Foundation::FALSE;
use windows_sys::Win32::Security::Cryptography::{
    AT_KEYEXCHANGE, AT_SIGNATURE, CALG_RSA_SIGN, CERT_CHAIN_CONTEXT, CERT_CHAIN_PARA, CERT_CONTEXT,
    CERT_FIND_EXISTING, CERT_FRIENDLY_NAME_PROP_ID, CERT_KEY_PROV_INFO_PROP_ID,
    CERT_NAME_FRIENDLY_DISPLAY_TYPE, CERT_NCRYPT_KEY_SPEC, CERT_STORE_ADD_REPLACE_EXISTING,
    CERT_STORE_OPEN_EXISTING_FLAG, CERT_STORE_PROV_SYSTEM_W, CERT_STORE_READONLY_FLAG,
    CERT_SYSTEM_STORE_CURRENT_USER, CERT_SYSTEM_STORE_LOCAL_MACHINE,
    CRYPT_ACQUIRE_ALLOW_NCRYPT_KEY_FLAG, CRYPT_ACQUIRE_SILENT_FLAG, CRYPT_DELETEKEYSET,
    CRYPT_EXPORTABLE, CRYPT_INTEGER_BLOB, CRYPT_KEY_PROV_INFO, CRYPT_NEWKEYSET,
    CertAddCertificateContextToStore, CertCloseStore, CertCreateCertificateContext,
    CertDeleteCertificateFromStore, CertEnumCertificatesInStore, CertFindCertificateInStore,
    CertFreeCertificateChain, CertFreeCertificateContext, CertGetCertificateChain,
    CertGetNameStringW, CertGetPublicKeyLength, CertOpenStore, CertSetCertificateContextProperty,
    CryptAcquireCertificatePrivateKey, CryptAcquireContextW, CryptDestroyKey, CryptGetKeyParam,
    CryptGetProvParam, CryptGetUserKey, CryptImportKey, CryptReleaseContext, HCERTSTORE, KP_ALGID,
    NCRYPT_ALGORITHM_GROUP_PROPERTY, NCRYPT_LENGTH_PROPERTY, NCryptDeleteKey, NCryptFreeObject,
    NCryptGetProperty, PKCS_7_ASN_ENCODING, PP_CONTAINER, PP_NAME, PP_PROVTYPE, PROV_RSA_AES,
    PROV_RSA_FULL, X509_ASN_ENCODING,
};

#[expect(
    unsafe_code,
    reason = "CKeyStore interacts with Windows CryptoAPI certificate stores, key containers, and CNG"
)]
mod native {
    use super::{
        AT_KEYEXCHANGE, AT_SIGNATURE, CALG_RSA_SIGN, CERT_CHAIN_CONTEXT, CERT_CHAIN_PARA,
        CERT_CONTEXT, CERT_FIND_EXISTING, CERT_FRIENDLY_NAME_PROP_ID, CERT_KEY_PROV_INFO_PROP_ID,
        CERT_NAME_FRIENDLY_DISPLAY_TYPE, CERT_NCRYPT_KEY_SPEC, CERT_STORE_ADD_REPLACE_EXISTING,
        CERT_STORE_OPEN_EXISTING_FLAG, CERT_STORE_PROV_SYSTEM_W, CERT_STORE_READONLY_FLAG,
        CERT_SYSTEM_STORE_CURRENT_USER, CERT_SYSTEM_STORE_LOCAL_MACHINE,
        CRYPT_ACQUIRE_ALLOW_NCRYPT_KEY_FLAG, CRYPT_ACQUIRE_SILENT_FLAG, CRYPT_DELETEKEYSET,
        CRYPT_EXPORTABLE, CRYPT_INTEGER_BLOB, CRYPT_KEY_PROV_INFO, CRYPT_NEWKEYSET,
        CertAddCertificateContextToStore, CertCloseStore, CertCreateCertificateContext,
        CertDeleteCertificateFromStore, CertEnumCertificatesInStore, CertFindCertificateInStore,
        CertFreeCertificateChain, CertFreeCertificateContext, CertGetCertificateChain,
        CertGetNameStringW, CertGetPublicKeyLength, CertOpenStore,
        CertSetCertificateContextProperty, CryptAcquireCertificatePrivateKey, CryptAcquireContextW,
        CryptDestroyKey, CryptGetKeyParam, CryptGetProvParam, CryptGetUserKey, CryptImportKey,
        CryptReleaseContext, FALSE, HCERTSTORE, KP_ALGID, NCRYPT_ALGORITHM_GROUP_PROPERTY,
        NCRYPT_LENGTH_PROPERTY, NCryptDeleteKey, NCryptFreeObject, NCryptGetProperty,
        PKCS_7_ASN_ENCODING, PP_CONTAINER, PP_NAME, PP_PROVTYPE, PROV_RSA_AES, PROV_RSA_FULL,
        X509_ASN_ENCODING, hresult_message, last_error_message, ptr, to_wide_null,
    };

    pub(super) struct OwnedKeyHandles {
        pub(super) is_rsa: bool,
        pub(super) h_crypt_prov: usize,
        pub(super) h_crypt_key: usize,
        pub(super) key_length: i32,
    }

    impl OwnedKeyHandles {
        pub(super) fn take_raw(&mut self) -> (bool, usize, usize, i32) {
            let prov = std::mem::take(&mut self.h_crypt_prov);
            let key = std::mem::take(&mut self.h_crypt_key);
            (self.is_rsa, prov, key, self.key_length)
        }
    }

    impl Drop for OwnedKeyHandles {
        fn drop(&mut self) {
            if self.h_crypt_key != 0 {
                // SAFETY: Unclaimed CAPI key handle released on early error.
                unsafe {
                    let _ = CryptDestroyKey(self.h_crypt_key);
                }
                if self.h_crypt_prov != 0 {
                    // SAFETY: Unclaimed CAPI provider handle released on early error.
                    unsafe {
                        let _ = CryptReleaseContext(self.h_crypt_prov, 0);
                    }
                }
            } else if self.h_crypt_prov != 0 {
                // SAFETY: Unclaimed CNG key handle released on early error.
                unsafe {
                    let _ = NCryptFreeObject(self.h_crypt_prov);
                }
            }
        }
    }

    pub(super) struct StoreEntry {
        pub(super) alias: String,
        pub(super) cert_chain_ders: Vec<Vec<u8>>,
        pub(super) key: Option<OwnedKeyHandles>,
    }

    struct OwnedCertStore(HCERTSTORE);

    impl Drop for OwnedCertStore {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was opened by `CertOpenStore`.
                unsafe {
                    let _ = CertCloseStore(self.0, 0);
                }
            }
        }
    }

    struct OwnedCertContext(*mut CERT_CONTEXT);

    impl Drop for OwnedCertContext {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was created by `CertCreateCertificateContext`.
                unsafe {
                    let _ = CertFreeCertificateContext(self.0);
                }
            }
        }
    }

    pub(super) fn location_flag(location: i32) -> std::result::Result<u32, &'static str> {
        match location {
            0 => Ok(CERT_SYSTEM_STORE_CURRENT_USER),
            1 => Ok(CERT_SYSTEM_STORE_LOCAL_MACHINE),
            _ => Err("jCertStoreLocation is not a valid value"),
        }
    }

    fn cert_friendly_name(p_cert: *const CERT_CONTEXT) -> String {
        // SAFETY: Sizing call for certificate friendly display name.
        let chars = unsafe {
            CertGetNameStringW(
                p_cert,
                CERT_NAME_FRIENDLY_DISPLAY_TYPE,
                0,
                ptr::null(),
                ptr::null_mut(),
                0,
            )
        };
        if chars <= 1 {
            return String::new();
        }
        let len = usize::try_from(chars).unwrap_or(0);
        let mut buf = vec![0u16; len];
        // SAFETY: `buf` has space for `chars` UTF-16 code units.
        let written = unsafe {
            CertGetNameStringW(
                p_cert,
                CERT_NAME_FRIENDLY_DISPLAY_TYPE,
                0,
                ptr::null(),
                buf.as_mut_ptr(),
                chars,
            )
        };
        let end = usize::try_from(written)
            .unwrap_or(0)
            .saturating_sub(1)
            .min(buf.len());
        String::from_utf16_lossy(buf.get(..end).unwrap_or(&[]))
    }

    fn cert_context_der(p_cert: *const CERT_CONTEXT) -> Option<Vec<u8>> {
        if p_cert.is_null() {
            return None;
        }
        // SAFETY: `p_cert` is a valid Windows `CERT_CONTEXT`.
        let ctx = unsafe { &*p_cert };
        let len = usize::try_from(ctx.cbCertEncoded).ok()?;
        if ctx.pbCertEncoded.is_null() || len == 0 {
            return None;
        }
        // SAFETY: `pbCertEncoded` points to `cbCertEncoded` DER bytes.
        let slice = unsafe { std::slice::from_raw_parts(ctx.pbCertEncoded, len) };
        Some(slice.to_vec())
    }

    fn build_cert_chain_ders(store: HCERTSTORE, p_cert: *const CERT_CONTEXT) -> Vec<Vec<u8>> {
        let mut chain_para: CERT_CHAIN_PARA = // SAFETY: Plain Win32 POD struct.
            unsafe { std::mem::zeroed() };
        chain_para.cbSize = u32::try_from(size_of::<CERT_CHAIN_PARA>()).unwrap_or(0);
        let mut p_chain_ctx: *mut CERT_CHAIN_CONTEXT = ptr::null_mut();
        // SAFETY: Queries Windows certificate chain rooted in `store`.
        let ok = unsafe {
            CertGetCertificateChain(
                ptr::null_mut(),
                p_cert,
                ptr::null(),
                store,
                &raw const chain_para,
                0,
                ptr::null(),
                &raw mut p_chain_ctx,
            )
        };
        let mut ders = Vec::new();
        if ok != FALSE && !p_chain_ctx.is_null() {
            // SAFETY: `p_chain_ctx` is a valid chain context returned by `CertGetCertificateChain`.
            unsafe {
                let ctx = &*p_chain_ctx;
                if ctx.cChain > 0 && !ctx.rgpChain.is_null() {
                    let simple_chain_ptr = *ctx.rgpChain;
                    if !simple_chain_ptr.is_null() {
                        let simple = &*simple_chain_ptr;
                        let elem_count = usize::try_from(simple.cElement).unwrap_or(0);
                        if elem_count > 0 && !simple.rgpElement.is_null() {
                            let elems = std::slice::from_raw_parts(simple.rgpElement, elem_count);
                            for &elem_ptr in elems {
                                if !elem_ptr.is_null() {
                                    let elem = &*elem_ptr;
                                    if let Some(der) = cert_context_der(elem.pCertContext) {
                                        ders.push(der);
                                    }
                                }
                            }
                        }
                    }
                }
                CertFreeCertificateChain(p_chain_ctx);
            }
        }
        if ders.is_empty()
            && let Some(der) = cert_context_der(p_cert)
        {
            ders.push(der);
        }
        ders
    }

    fn public_key_length(p_cert: *const CERT_CONTEXT) -> i32 {
        // SAFETY: `p_cert` is a valid `CERT_CONTEXT`.
        let ctx = unsafe { &*p_cert };
        if ctx.pCertInfo.is_null() {
            return 0;
        }
        // SAFETY: `pCertInfo` points to a valid `CERT_INFO`.
        let spki = unsafe { &(*ctx.pCertInfo).SubjectPublicKeyInfo };
        // SAFETY: Queries public key length in bits.
        let bits = unsafe { CertGetPublicKeyLength(X509_ASN_ENCODING | PKCS_7_ASN_ENCODING, spki) };
        i32::try_from(bits).unwrap_or(0)
    }

    fn acquire_private_key_for_cert(p_cert: *const CERT_CONTEXT) -> Option<OwnedKeyHandles> {
        let mut h_prov_or_key: usize = 0;
        let mut key_spec: u32 = 0;
        let mut caller_free: i32 = FALSE;
        // SAFETY: Attempts to silently acquire the private key associated with `p_cert`.
        let ok = unsafe {
            CryptAcquireCertificatePrivateKey(
                p_cert,
                CRYPT_ACQUIRE_ALLOW_NCRYPT_KEY_FLAG | CRYPT_ACQUIRE_SILENT_FLAG,
                ptr::null(),
                &raw mut h_prov_or_key,
                &raw mut key_spec,
                &raw mut caller_free,
            )
        };
        if ok == FALSE || h_prov_or_key == 0 {
            return None;
        }

        if key_spec == CERT_NCRYPT_KEY_SPEC {
            let mut alg_buf = [0u16; 32];
            let mut alg_bytes: u32 = 0;
            let alg_buf_len = u32::try_from(size_of_val(&alg_buf)).unwrap_or(64);
            // SAFETY: Queries CNG algorithm group property.
            let hr = unsafe {
                NCryptGetProperty(
                    h_prov_or_key,
                    NCRYPT_ALGORITHM_GROUP_PROPERTY,
                    alg_buf.as_mut_ptr().cast::<u8>(),
                    alg_buf_len,
                    &raw mut alg_bytes,
                    0,
                )
            };
            if hr < 0 {
                // SAFETY: Release acquired CNG key handle on error.
                unsafe {
                    let _ = NCryptFreeObject(h_prov_or_key);
                }
                return None;
            }
            let u16_count = (usize::try_from(alg_bytes).unwrap_or(0) / 2).min(alg_buf.len());
            let alg_group = String::from_utf16_lossy(alg_buf.get(..u16_count).unwrap_or(&[]))
                .trim_end_matches('\0')
                .to_string();
            let is_rsa = match alg_group.as_str() {
                "RSA" => true,
                "ECDSA" | "ECDH" => false,
                _ => {
                    // SAFETY: Unsupported key algorithm; release handle.
                    unsafe {
                        let _ = NCryptFreeObject(h_prov_or_key);
                    }
                    return None;
                }
            };

            let mut key_bits: u32 = 0;
            let mut out_bytes: u32 = 0;
            let bits_len = u32::try_from(size_of::<u32>()).unwrap_or(4);
            // SAFETY: Queries CNG key bit length.
            let len_hr = unsafe {
                NCryptGetProperty(
                    h_prov_or_key,
                    NCRYPT_LENGTH_PROPERTY,
                    (&raw mut key_bits).cast::<u8>(),
                    bits_len,
                    &raw mut out_bytes,
                    0,
                )
            };
            let key_length = if len_hr >= 0 && key_bits > 0 {
                i32::try_from(key_bits).unwrap_or_else(|_| public_key_length(p_cert))
            } else {
                public_key_length(p_cert)
            };
            return Some(OwnedKeyHandles {
                is_rsa,
                h_crypt_prov: h_prov_or_key,
                h_crypt_key: 0,
                key_length,
            });
        }

        // Legacy CryptoAPI CSP key
        let mut h_user_key: usize = 0;
        // SAFETY: Retrieves the user key handle corresponding to `key_spec`.
        let key_ok = unsafe { CryptGetUserKey(h_prov_or_key, key_spec, &raw mut h_user_key) };
        if key_ok == FALSE || h_user_key == 0 {
            // SAFETY: Release acquired provider handle when user key lookup fails.
            unsafe {
                let _ = CryptReleaseContext(h_prov_or_key, 0);
            }
            return None;
        }
        let key_length = public_key_length(p_cert);
        Some(OwnedKeyHandles {
            is_rsa: true,
            h_crypt_prov: h_prov_or_key,
            h_crypt_key: h_user_key,
            key_length,
        })
    }

    pub(super) fn load_store_entries(
        store_name: &str,
        location: i32,
    ) -> std::result::Result<Vec<StoreEntry>, String> {
        let loc_flag = location_flag(location).map_err(ToString::to_string)?;
        let store_w = to_wide_null(store_name);
        // SAFETY: Opens the requested Windows system certificate store read-only.
        let store_raw = unsafe {
            CertOpenStore(
                CERT_STORE_PROV_SYSTEM_W,
                0,
                0,
                CERT_STORE_OPEN_EXISTING_FLAG | CERT_STORE_READONLY_FLAG | loc_flag,
                store_w.as_ptr().cast(),
            )
        };
        if store_raw.is_null() {
            return Err(last_error_message("CertOpenStore failed"));
        }
        let store = OwnedCertStore(store_raw);
        let is_root = store_name.eq_ignore_ascii_case("ROOT");

        let mut entries = Vec::new();
        let mut prev: *mut CERT_CONTEXT = ptr::null_mut();
        loop {
            // SAFETY: Enumerates certificates in `store`; previous context is freed automatically.
            let curr = unsafe { CertEnumCertificatesInStore(store.0, prev) };
            if curr.is_null() {
                break;
            }
            prev = curr;

            let cert_chain_ders = build_cert_chain_ders(store.0, curr);
            if cert_chain_ders.is_empty() {
                continue;
            }
            let alias = cert_friendly_name(curr);
            let key = if is_root {
                None
            } else {
                acquire_private_key_for_cert(curr)
            };
            entries.push(StoreEntry {
                alias,
                cert_chain_ders,
                key,
            });
        }
        Ok(entries)
    }

    fn query_prov_string_param(h_prov: usize, param: u32) -> Option<String> {
        let mut len: u32 = 0;
        // SAFETY: Sizing call for `CryptGetProvParam`.
        let ok = unsafe { CryptGetProvParam(h_prov, param, ptr::null_mut(), &raw mut len, 0) };
        if ok == FALSE || len == 0 {
            return None;
        }
        let mut buf = vec![0u8; usize::try_from(len).ok()?];
        // SAFETY: `buf` has capacity `len`.
        let ok = unsafe { CryptGetProvParam(h_prov, param, buf.as_mut_ptr(), &raw mut len, 0) };
        if ok == FALSE {
            return None;
        }
        let trimmed: Vec<u8> = buf.into_iter().take_while(|&b| b != 0).collect();
        Some(String::from_utf8_lossy(&trimmed).into_owned())
    }

    pub(super) enum StoreCertError {
        CertParsing(String),
        KeyStore(String),
    }

    #[expect(
        clippy::too_many_lines,
        reason = "handles Windows certificate store import, friendly name, and private key binding"
    )]
    pub(super) fn store_certificate_native(
        store_name: &str,
        location: i32,
        alias: &str,
        cert_der: &[u8],
        h_crypt_prov: usize,
        h_crypt_key: usize,
    ) -> std::result::Result<(), StoreCertError> {
        let loc_flag =
            location_flag(location).map_err(|m| StoreCertError::KeyStore(m.to_string()))?;
        let store_w = to_wide_null(store_name);
        // SAFETY: Opens the target Windows certificate store for writing.
        let store_raw = unsafe {
            CertOpenStore(
                CERT_STORE_PROV_SYSTEM_W,
                0,
                0,
                loc_flag,
                store_w.as_ptr().cast(),
            )
        };
        if store_raw.is_null() {
            return Err(StoreCertError::KeyStore(last_error_message(
                "CertOpenStore failed",
            )));
        }
        let store = OwnedCertStore(store_raw);

        let cert_len = u32::try_from(cert_der.len())
            .map_err(|_| StoreCertError::CertParsing("Certificate size overflow".to_string()))?;
        // SAFETY: Parses DER-encoded X.509 certificate into a `CERT_CONTEXT`.
        let cert_raw = unsafe {
            CertCreateCertificateContext(
                X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
                cert_der.as_ptr(),
                cert_len,
            )
        };
        if cert_raw.is_null() {
            return Err(StoreCertError::CertParsing(last_error_message(
                "CertCreateCertificateContext failed",
            )));
        }
        let cert = OwnedCertContext(cert_raw);

        // Set CERT_FRIENDLY_NAME_PROP_ID
        let mut alias_w = to_wide_null(alias);
        let alias_bytes_len = u32::try_from(alias_w.len() * 2).unwrap_or(0);
        let name_blob = CRYPT_INTEGER_BLOB {
            cbData: alias_bytes_len,
            pbData: alias_w.as_mut_ptr().cast::<u8>(),
        };
        // SAFETY: Attaches the UTF-16 friendly name property to `cert`.
        let ok = unsafe {
            CertSetCertificateContextProperty(
                cert.0,
                CERT_FRIENDLY_NAME_PROP_ID,
                0,
                (&raw const name_blob).cast(),
            )
        };
        if ok == FALSE {
            return Err(StoreCertError::KeyStore(last_error_message(
                "CertSetCertificateContextProperty(CERT_FRIENDLY_NAME_PROP_ID) failed",
            )));
        }

        // Link private key provider info when a CAPI key is supplied.
        if h_crypt_prov != 0 && h_crypt_key != 0 {
            let container =
                query_prov_string_param(h_crypt_prov, PP_CONTAINER).ok_or_else(|| {
                    StoreCertError::KeyStore("Unable to query key container".to_string())
                })?;
            let prov_name = query_prov_string_param(h_crypt_prov, PP_NAME).ok_or_else(|| {
                StoreCertError::KeyStore("Unable to query provider name".to_string())
            })?;
            let mut prov_type: u32 = PROV_RSA_AES;
            let mut prov_type_len = u32::try_from(size_of::<u32>()).unwrap_or(4);
            // SAFETY: Queries CryptoAPI provider type.
            let _ = unsafe {
                CryptGetProvParam(
                    h_crypt_prov,
                    PP_PROVTYPE,
                    (&raw mut prov_type).cast::<u8>(),
                    &raw mut prov_type_len,
                    0,
                )
            };
            let mut alg_id: u32 = 0;
            let mut alg_len = u32::try_from(size_of::<u32>()).unwrap_or(4);
            // SAFETY: Queries key algorithm ID to determine `AT_SIGNATURE` vs `AT_KEYEXCHANGE`.
            let _ = unsafe {
                CryptGetKeyParam(
                    h_crypt_key,
                    KP_ALGID,
                    (&raw mut alg_id).cast::<u8>(),
                    &raw mut alg_len,
                    0,
                )
            };
            let key_spec = if alg_id == CALG_RSA_SIGN {
                AT_SIGNATURE
            } else {
                AT_KEYEXCHANGE
            };

            let mut container_w = to_wide_null(&container);
            let mut prov_name_w = to_wide_null(&prov_name);
            let prov_info = CRYPT_KEY_PROV_INFO {
                pwszContainerName: container_w.as_mut_ptr(),
                pwszProvName: prov_name_w.as_mut_ptr(),
                dwProvType: prov_type,
                dwFlags: 0,
                cProvParam: 0,
                rgProvParam: ptr::null_mut(),
                dwKeySpec: key_spec,
            };
            // SAFETY: Attaches private key provider metadata to `cert`.
            let ok = unsafe {
                CertSetCertificateContextProperty(
                    cert.0,
                    CERT_KEY_PROV_INFO_PROP_ID,
                    0,
                    (&raw const prov_info).cast(),
                )
            };
            if ok == FALSE {
                return Err(StoreCertError::KeyStore(last_error_message(
                    "CertSetCertificateContextProperty(CERT_KEY_PROV_INFO_PROP_ID) failed",
                )));
            }
        }

        // SAFETY: Adds or replaces the certificate in `store`.
        let added = unsafe {
            CertAddCertificateContextToStore(
                store.0,
                cert.0,
                CERT_STORE_ADD_REPLACE_EXISTING,
                ptr::null_mut(),
            )
        };
        if added == FALSE {
            return Err(StoreCertError::KeyStore(last_error_message(
                "CertAddCertificateContextToStore failed",
            )));
        }
        Ok(())
    }

    pub(super) fn remove_certificate_native(
        store_name: &str,
        location: i32,
        alias: &str,
        cert_der: &[u8],
    ) -> std::result::Result<(), StoreCertError> {
        let loc_flag =
            location_flag(location).map_err(|m| StoreCertError::KeyStore(m.to_string()))?;
        let store_w = to_wide_null(store_name);
        // SAFETY: Opens the target Windows certificate store.
        let store_raw = unsafe {
            CertOpenStore(
                CERT_STORE_PROV_SYSTEM_W,
                0,
                0,
                loc_flag,
                store_w.as_ptr().cast(),
            )
        };
        if store_raw.is_null() {
            return Err(StoreCertError::KeyStore(last_error_message(
                "CertOpenStore failed",
            )));
        }
        let store = OwnedCertStore(store_raw);

        let cert_len = u32::try_from(cert_der.len())
            .map_err(|_| StoreCertError::CertParsing("Certificate size overflow".to_string()))?;
        // SAFETY: Creates a lookup context for `CertFindCertificateInStore`.
        let cert_raw = unsafe {
            CertCreateCertificateContext(
                X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
                cert_der.as_ptr(),
                cert_len,
            )
        };
        if cert_raw.is_null() {
            return Err(StoreCertError::CertParsing(last_error_message(
                "CertCreateCertificateContext failed",
            )));
        }
        let cert = OwnedCertContext(cert_raw);

        let mut prev: *mut CERT_CONTEXT = ptr::null_mut();
        loop {
            // SAFETY: Searches for matching certificate context in `store`.
            let found = unsafe {
                CertFindCertificateInStore(
                    store.0,
                    X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
                    0,
                    CERT_FIND_EXISTING,
                    cert.0.cast(),
                    prev,
                )
            };
            if found.is_null() {
                break;
            }
            prev = found;
            let friendly = cert_friendly_name(found);
            if friendly == alias {
                // SAFETY: `CertDeleteCertificateFromStore` always frees `found`.
                let ok = unsafe { CertDeleteCertificateFromStore(found) };
                if ok == FALSE {
                    return Err(StoreCertError::KeyStore(last_error_message(
                        "CertDeleteCertificateFromStore failed",
                    )));
                }
                break;
            }
        }
        Ok(())
    }

    pub(super) fn destroy_key_container_native(
        container_name: &str,
    ) -> std::result::Result<(), String> {
        let container_w = to_wide_null(container_name);
        let mut h_prov: usize = 0;
        // SAFETY: Deletes the named CryptoAPI key container.
        let mut ok = unsafe {
            CryptAcquireContextW(
                &raw mut h_prov,
                container_w.as_ptr(),
                ptr::null(),
                PROV_RSA_AES,
                CRYPT_DELETEKEYSET,
            )
        };
        if ok == FALSE {
            // SAFETY: Fallback to `PROV_RSA_FULL`.
            ok = unsafe {
                CryptAcquireContextW(
                    &raw mut h_prov,
                    container_w.as_ptr(),
                    ptr::null(),
                    PROV_RSA_FULL,
                    CRYPT_DELETEKEYSET,
                )
            };
        }
        if ok == FALSE {
            return Err(last_error_message(
                "CryptAcquireContextW(CRYPT_DELETEKEYSET) failed",
            ));
        }
        Ok(())
    }

    pub(super) fn remove_cng_key_native(k: usize) -> std::result::Result<(), String> {
        if k == 0 {
            return Err("Null CNG key handle".to_string());
        }
        // SAFETY: Deletes the persisted CNG key referenced by `k`.
        let hr = unsafe { NCryptDeleteKey(k, 0) };
        if hr < 0 {
            return Err(hresult_message("NCryptDeleteKey failed", hr));
        }
        Ok(())
    }

    pub(super) fn store_private_key_native(
        container_name: &str,
        key_blob: &[u8],
    ) -> std::result::Result<(usize, usize), String> {
        let container_w = to_wide_null(container_name);
        let mut h_prov: usize = 0;
        // SAFETY: Creates a new key container for the imported private key.
        let mut ok = unsafe {
            CryptAcquireContextW(
                &raw mut h_prov,
                container_w.as_ptr(),
                ptr::null(),
                PROV_RSA_AES,
                CRYPT_NEWKEYSET,
            )
        };
        if ok == FALSE {
            // SAFETY: Retry with `PROV_RSA_FULL`.
            ok = unsafe {
                CryptAcquireContextW(
                    &raw mut h_prov,
                    container_w.as_ptr(),
                    ptr::null(),
                    PROV_RSA_FULL,
                    CRYPT_NEWKEYSET,
                )
            };
        }
        if ok == FALSE || h_prov == 0 {
            return Err(last_error_message("CryptAcquireContextW failed"));
        }

        let blob_len =
            u32::try_from(key_blob.len()).map_err(|_| "Key blob too large".to_string())?;
        let mut h_key: usize = 0;
        // SAFETY: Imports the `PRIVATEKEYBLOB` into `h_prov`.
        let import_ok = unsafe {
            CryptImportKey(
                h_prov,
                key_blob.as_ptr(),
                blob_len,
                0,
                CRYPT_EXPORTABLE,
                &raw mut h_key,
            )
        };
        if import_ok == FALSE || h_key == 0 {
            let msg = last_error_message("CryptImportKey failed");
            // SAFETY: Release provider handle on import failure.
            unsafe {
                let _ = CryptReleaseContext(h_prov, 0);
            }
            return Err(msg);
        }
        Ok((h_prov, h_key))
    }
}

fn read_store_location(receiver: &Value) -> i32 {
    if receiver.is_null() {
        return 0;
    }
    receiver
        .as_object_ref()
        .ok()
        .and_then(|obj| obj.value("storeLocation").ok())
        .and_then(|val| val.as_i32().ok())
        .unwrap_or(0)
}

#[intrinsic_method(
    "sun/security/mscapi/CKeyStore.destroyKeyContainer(Ljava/lang/String;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn destroy_key_container<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let key_container_name = Value::Object(parameters.pop_reference()?);
    let _receiver = parameters.pop().ok();
    if key_container_name.is_null() {
        return Err(throw_exception(
            &thread,
            "java/security/KeyStoreException",
            "Key container name is null",
        )
        .await);
    }
    let container_str = key_container_name.as_string()?;
    if let Err(message) = native::destroy_key_container_native(&container_str) {
        return Err(throw_exception(&thread, "java/security/KeyStoreException", &message).await);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/security/mscapi/CKeyStore.generateRSAPrivateKeyBlob(I[B[B[B[B[B[B[B[B)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn generate_rsaprivate_key_blob<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let crt_coeff = Value::Object(parameters.pop_reference()?);
    let exp_q = Value::Object(parameters.pop_reference()?);
    let exp_p = Value::Object(parameters.pop_reference()?);
    let prime_q = Value::Object(parameters.pop_reference()?);
    let prime_p = Value::Object(parameters.pop_reference()?);
    let priv_exp = Value::Object(parameters.pop_reference()?);
    let pub_exp = Value::Object(parameters.pop_reference()?);
    let modulus = Value::Object(parameters.pop_reference()?);
    let key_bit_length = parameters.pop_int()?;
    let _receiver = parameters.pop().ok();

    if modulus.is_null()
        || pub_exp.is_null()
        || priv_exp.is_null()
        || prime_p.is_null()
        || prime_q.is_null()
        || exp_p.is_null()
        || exp_q.is_null()
        || crt_coeff.is_null()
    {
        return Err(throw_exception(
            &thread,
            "java/security/InvalidKeyException",
            "RSA key parameter is null",
        )
        .await);
    }

    let blob = build_rsa_private_key_blob(
        key_bit_length,
        &signed_to_bytes(&modulus.as_byte_vec_ref()?),
        &signed_to_bytes(&pub_exp.as_byte_vec_ref()?),
        &signed_to_bytes(&priv_exp.as_byte_vec_ref()?),
        &signed_to_bytes(&prime_p.as_byte_vec_ref()?),
        &signed_to_bytes(&prime_q.as_byte_vec_ref()?),
        &signed_to_bytes(&exp_p.as_byte_vec_ref()?),
        &signed_to_bytes(&exp_q.as_byte_vec_ref()?),
        &signed_to_bytes(&crt_coeff.as_byte_vec_ref()?),
    );
    match blob {
        Ok(bytes) => Ok(Some(new_byte_array(&thread, &bytes).await?)),
        Err(message) => {
            Err(throw_exception(&thread, "java/security/InvalidKeyException", message).await)
        }
    }
}

#[intrinsic_method(
    "sun/security/mscapi/CKeyStore.loadKeysOrCertificateChains(Ljava/lang/String;I)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn load_keys_or_certificate_chains<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let cert_store_location = parameters.pop_int()?;
    let cert_store_name = Value::Object(parameters.pop_reference()?);
    let receiver = parameters.pop()?;

    if cert_store_name.is_null() {
        return Err(throw_exception(
            &thread,
            "java/security/KeyStoreException",
            "Certificate store name is null",
        )
        .await);
    }
    let store_name = cert_store_name.as_string()?;
    let mut entries = match native::load_store_entries(&store_name, cert_store_location) {
        Ok(entries) => entries,
        Err(message) => {
            return Err(
                throw_exception(&thread, "java/security/KeyStoreException", &message).await,
            );
        }
    };

    let base_class = thread.class("sun/security/mscapi/CKeyStore").await?;
    let gen_cert =
        base_class.try_get_method("generateCertificate", "([BLjava/util/Collection;)V")?;
    let gen_cert_chain = base_class.try_get_method(
        "generateCertificateChain",
        "(Ljava/lang/String;Ljava/util/Collection;)V",
    )?;
    let gen_key_and_chain = base_class.try_get_method(
        "generateKeyAndCertificateChain",
        "(ZLjava/lang/String;JJILjava/util/Collection;)V",
    )?;

    for entry in &mut entries {
        let cert_list = thread.object("java/util/ArrayList", "", &[]).await?;
        for der in &entry.cert_chain_ders {
            let der_val = new_byte_array(&thread, der).await?;
            let _ = thread
                .execute(
                    &base_class,
                    &gen_cert,
                    &[receiver.clone(), der_val, cert_list.clone()],
                )
                .await?;
        }
        let alias_val = entry.alias.as_str().to_object(&thread).await?;
        if let Some(key) = &mut entry.key {
            let (is_rsa, h_prov, h_key, key_len) = key.take_raw();
            let _ = thread
                .execute(
                    &base_class,
                    &gen_key_and_chain,
                    &[
                        receiver.clone(),
                        Value::from(is_rsa),
                        alias_val,
                        Value::Long(jlong_from_handle(h_prov)),
                        Value::Long(jlong_from_handle(h_key)),
                        Value::Int(key_len),
                        cert_list,
                    ],
                )
                .await?;
        } else {
            let _ = thread
                .execute(
                    &base_class,
                    &gen_cert_chain,
                    &[receiver.clone(), alias_val, cert_list],
                )
                .await?;
        }
    }

    Ok(None)
}

#[intrinsic_method(
    "sun/security/mscapi/CKeyStore.removeCertificate(Ljava/lang/String;Ljava/lang/String;[BI)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn remove_certificate<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let cert_encoding_size = parameters.pop_int()?;
    let cert_encoding = Value::Object(parameters.pop_reference()?);
    let cert_alias_name = Value::Object(parameters.pop_reference()?);
    let cert_store_name = Value::Object(parameters.pop_reference()?);
    let receiver = parameters.pop()?;

    if cert_store_name.is_null() || cert_alias_name.is_null() || cert_encoding.is_null() {
        return Err(throw_exception(
            &thread,
            "java/security/KeyStoreException",
            "Null argument to removeCertificate",
        )
        .await);
    }
    let store_name = cert_store_name.as_string()?;
    let alias = cert_alias_name.as_string()?;
    let raw_bytes = signed_to_bytes(&cert_encoding.as_byte_vec_ref()?);
    let size = usize::try_from(cert_encoding_size)
        .unwrap_or(0)
        .min(raw_bytes.len());
    let location = read_store_location(&receiver);

    match native::remove_certificate_native(
        &store_name,
        location,
        &alias,
        raw_bytes.get(..size).unwrap_or(&[]),
    ) {
        Ok(()) => Ok(None),
        Err(native::StoreCertError::CertParsing(msg)) => Err(throw_exception(
            &thread,
            "java/security/cert/CertificateParsingException",
            &msg,
        )
        .await),
        Err(native::StoreCertError::KeyStore(msg)) => {
            Err(throw_exception(&thread, "java/security/KeyStoreException", &msg).await)
        }
    }
}

#[intrinsic_method(
    "sun/security/mscapi/CKeyStore.removeCngKey(J)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn remove_cng_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let k = handle_from_jlong(parameters.pop_long()?);
    let _receiver = parameters.pop().ok();
    if let Err(message) = native::remove_cng_key_native(k) {
        return Err(throw_exception(&thread, "java/security/KeyStoreException", &message).await);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/security/mscapi/CKeyStore.storeCertificate(Ljava/lang/String;Ljava/lang/String;[BIJJ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn store_certificate<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_crypt_key = handle_from_jlong(parameters.pop_long()?);
    let h_crypt_prov = handle_from_jlong(parameters.pop_long()?);
    let cert_encoding_size = parameters.pop_int()?;
    let cert_encoding = Value::Object(parameters.pop_reference()?);
    let cert_alias_name = Value::Object(parameters.pop_reference()?);
    let cert_store_name = Value::Object(parameters.pop_reference()?);
    let receiver = parameters.pop()?;

    if cert_store_name.is_null() || cert_alias_name.is_null() || cert_encoding.is_null() {
        return Err(throw_exception(
            &thread,
            "java/security/KeyStoreException",
            "Null argument to storeCertificate",
        )
        .await);
    }
    let store_name = cert_store_name.as_string()?;
    let alias = cert_alias_name.as_string()?;
    let raw_bytes = signed_to_bytes(&cert_encoding.as_byte_vec_ref()?);
    let size = usize::try_from(cert_encoding_size)
        .unwrap_or(0)
        .min(raw_bytes.len());
    let location = read_store_location(&receiver);

    match native::store_certificate_native(
        &store_name,
        location,
        &alias,
        raw_bytes.get(..size).unwrap_or(&[]),
        h_crypt_prov,
        h_crypt_key,
    ) {
        Ok(()) => Ok(None),
        Err(native::StoreCertError::CertParsing(msg)) => Err(throw_exception(
            &thread,
            "java/security/cert/CertificateParsingException",
            &msg,
        )
        .await),
        Err(native::StoreCertError::KeyStore(msg)) => {
            Err(throw_exception(&thread, "java/security/KeyStoreException", &msg).await)
        }
    }
}

#[intrinsic_method(
    "sun/security/mscapi/CKeyStore.storePrivateKey(Ljava/lang/String;[BLjava/lang/String;I)Lsun/security/mscapi/CPrivateKey;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn store_private_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let key_size = parameters.pop_int()?;
    let key_container_name = Value::Object(parameters.pop_reference()?);
    let key_blob = Value::Object(parameters.pop_reference()?);
    let alg = Value::Object(parameters.pop_reference()?);
    let _receiver = parameters.pop().ok();

    if key_container_name.is_null() || key_blob.is_null() {
        return Err(throw_exception(
            &thread,
            "java/security/KeyStoreException",
            "Null argument to storePrivateKey",
        )
        .await);
    }
    let container_str = key_container_name.as_string()?;
    let blob_bytes = signed_to_bytes(&key_blob.as_byte_vec_ref()?);
    let (h_prov, h_key) = match native::store_private_key_native(&container_str, &blob_bytes) {
        Ok(handles) => handles,
        Err(message) => {
            return Err(
                throw_exception(&thread, "java/security/KeyStoreException", &message).await,
            );
        }
    };

    let class = thread.class("sun/security/mscapi/CPrivateKey").await?;
    let of_method = class.try_get_method(
        "of",
        "(Ljava/lang/String;JJI)Lsun/security/mscapi/CPrivateKey;",
    )?;
    let key = thread
        .execute(
            &class,
            &of_method,
            &[
                alg,
                Value::Long(jlong_from_handle(h_prov)),
                Value::Long(jlong_from_handle(h_key)),
                Value::Int(key_size),
            ],
        )
        .await?;
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_root_keystore_loads_trusted_roots() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let root_store = thread
            .object("sun/security/mscapi/CKeyStore$ROOT", "", &[])
            .await?;
        let base_class = thread.class("sun/security/mscapi/CKeyStore").await?;
        let engine_load = base_class.try_get_method("engineLoad", "(Ljava/io/InputStream;[C)V")?;
        let _ = thread
            .execute(
                &base_class,
                &engine_load,
                &[root_store.clone(), Value::Object(None), Value::Object(None)],
            )
            .await?;

        let engine_size = base_class.try_get_method("engineSize", "()I")?;
        let size = thread
            .execute(&base_class, &engine_size, &[root_store])
            .await?
            .expect("size")
            .as_i32()?;
        assert!(
            size > 0,
            "expected Windows ROOT store to contain certificates"
        );
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_my_keystore_loads_cleanly() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let my_store = thread
            .object("sun/security/mscapi/CKeyStore$MY", "", &[])
            .await?;
        let base_class = thread.class("sun/security/mscapi/CKeyStore").await?;
        let engine_load = base_class.try_get_method("engineLoad", "(Ljava/io/InputStream;[C)V")?;
        let _ = thread
            .execute(
                &base_class,
                &engine_load,
                &[my_store, Value::Object(None), Value::Object(None)],
            )
            .await?;
        Ok(())
    }
}
