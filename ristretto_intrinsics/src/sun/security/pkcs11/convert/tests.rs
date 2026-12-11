#![expect(
    unsafe_code,
    reason = "Tests inspect marshaled Cryptoki C struct pointers and byte buffers"
)]

use super::attribute::{EncodedAttr, encode_java_attr_value};
use super::*;
use crate::sun::security::pkcs11::ffi::{
    CKA_ALLOWED_MECHANISMS, CKA_CLASS, CKA_END_DATE, CKA_KEY_TYPE, CKA_LABEL, CKA_PRIVATE,
    CKA_START_DATE, CKA_TOKEN, CkAesCtrParams, CkAttribute, CkCcmParams, CkEcdh1DeriveParams,
    CkEcdh2DeriveParams, CkGcmParams, CkGcmParamsNoIvBits, CkHkdfParams, CkKeyDerivationStringData,
    CkPbeParams, CkPkcs5Pbkd2Params, CkPkcs5Pbkd2Params2, CkRsaPkcsOaepParams, CkRsaPkcsPssParams,
    CkSalsa20Chacha20Poly1305Params, CkSsl3KeyMatParams, CkSsl3MasterKeyDeriveParams,
    CkTls12ExtendedMasterKeyDeriveParams, CkTls12KeyMatParams, CkTls12MasterKeyDeriveParams,
    CkTlsMacParams, CkTlsPrfParams, CkVersion,
};

#[test]
fn test_native_key_info_roundtrip() {
    let attrs = vec![(0u64, vec![4, 0, 0, 0]), (0x100u64, vec![0x1F, 0, 0, 0])];
    let wrapped = vec![0xAAu8, 0xBB, 0xCC];
    let blob = serialize_native_key_info(&attrs, Some(&wrapped));
    let (decoded_attrs, decoded_wrapped) = deserialize_native_key_info(&blob).expect("deserialize");
    assert_eq!(decoded_attrs, attrs);
    assert_eq!(decoded_wrapped, Some(wrapped));

    let unwrapped_blob = serialize_native_key_info(&attrs, None);
    let (decoded_attrs2, decoded_wrapped2) =
        deserialize_native_key_info(&unwrapped_blob).expect("deserialize");
    assert_eq!(decoded_attrs2, attrs);
    assert_eq!(decoded_wrapped2, None);

    assert!(deserialize_native_key_info(b"BAD!").is_none());
}

#[tokio::test]
async fn attribute_types_survive_a_native_round_trip() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let mechanisms = [CkUlong::from(1u8), CkUlong::from(0x1234u16)]
        .into_iter()
        .flat_map(CkUlong::to_ne_bytes)
        .collect::<Vec<_>>();
    for (kind, bytes) in [
        (CKA_TOKEN, vec![1]),
        (CKA_CLASS, CkUlong::from(42u8).to_ne_bytes().to_vec()),
        (CKA_LABEL, b"test token".to_vec()),
        (CKA_ALLOWED_MECHANISMS, mechanisms),
        (CKA_START_DATE, b"20261205".to_vec()),
        (0x8000_0123, vec![0, 0x80, 0xff]),
    ] {
        let value = ck_attr_bytes_to_java(&thread, kind, &bytes).await?;
        let EncodedAttr::Bytes(encoded) = encode_java_attr_value(&value, &mut Vec::new())? else {
            panic!("expected a scalar or primitive-array attribute");
        };
        assert_eq!(encoded, bytes, "attribute {kind:#x}");
    }
    for kind in [CKA_PRIVATE, CKA_KEY_TYPE, CKA_END_DATE] {
        assert!(ck_attr_bytes_to_java(&thread, kind, &[]).await?.is_null());
    }
    Ok(())
}

#[tokio::test]
async fn nested_template_keeps_child_attributes_alive() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let array_class = thread
        .class("[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;")
        .await?;
    let wrap_array = |values: Vec<Value>| -> Result<Value> {
        let reference = Reference::try_from((array_class.clone(), values))?;
        Ok(Value::try_new_object(vm.garbage_collector(), reference)?)
    };
    let label = new_char_array(&thread, b"nested").await?;
    let child = thread
        .object(
            "sun/security/pkcs11/wrapper/CK_ATTRIBUTE",
            "JLjava/lang/Object;",
            &[Value::Long(ck_ulong_to_jlong(CKA_LABEL)), label],
        )
        .await?;
    let children = wrap_array(vec![Value::Object(None), child])?;
    let parent = thread
        .object(
            "sun/security/pkcs11/wrapper/CK_ATTRIBUTE",
            "JLjava/lang/Object;",
            &[Value::Long(0x4000_0211), children],
        )
        .await?;
    let native = NativeTemplate::from_java(&wrap_array(vec![parent])?)?;
    assert_eq!(native.len(), 1);
    let attr = native.attrs.first().expect("outer attribute");
    let nested = native.nested.first().expect("owned child template");
    assert_eq!(
        { attr.ul_value_len },
        usize_to_ck_ulong(size_of::<CkAttribute>())
    );
    assert_eq!(attr.p_value.cast_const(), nested.attrs.as_ptr().cast());
    assert_eq!({ nested.attrs.first().expect("label").type_ }, CKA_LABEL);
    assert_eq!(
        nested.buffers.first().expect("owned label").as_ref(),
        b"nested"
    );
    Ok(())
}

#[tokio::test]
async fn heap_and_direct_buffers_respect_offsets_and_empty_ranges() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let heap = new_byte_array(&thread, &[7, 8, 9, 10]).await?;
    let direct = vm.native_memory().allocate(4).expect("four native bytes");
    vm.native_memory().write_bytes(direct, &[7, 8, 9, 10]);
    for (address, array) in [(0, heap.clone()), (direct, Value::Object(None))] {
        assert_eq!(
            read_input_bytes(thread.as_ref(), address, &array, 1, 2)?,
            [8, 9]
        );
        assert_eq!(validate_output_bounds(address, &array, 1, 2)?, 2);
        write_output_bytes(thread.as_ref(), address, &array, 1, &[0xff, 0x80])?;
        assert_eq!(
            read_input_bytes(thread.as_ref(), address, &array, 0, 4)?,
            [7, 0xff, 0x80, 10]
        );
    }
    vm.native_memory().free(direct);
    let null = Value::Object(None);
    assert_eq!(validate_output_bounds(0, &null, 0, 0)?, 0);
    assert_eq!(read_input_bytes(thread.as_ref(), 0, &null, 0, 0)?, [0u8; 0]);
    write_output_bytes(thread.as_ref(), 0, &null, 0, &[])?;
    for (array, offset, length) in [(&heap, -1, 1), (&heap, 0, -1), (&heap, 3, 2), (&null, 0, 1)] {
        assert!(read_input_bytes(thread.as_ref(), 0, array, offset, length).is_err());
        assert!(validate_output_bounds(0, array, offset, length).is_err());
    }
    assert!(write_output_bytes(thread.as_ref(), 0, &heap, 3, &[1, 2]).is_err());
    assert_eq!(heap.as_byte_vec_ref()?.as_ref(), &[7, -1, -128, 10]);
    Ok(())
}

#[tokio::test]
async fn chacha_poly1305_preserves_nonce_and_optional_associated_data() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let nonce = [0x81; 12];
    for associated in [None, Some(&[0x80, 0, 0xff][..])] {
        let aad = match associated {
            Some(bytes) => new_byte_array(&thread, bytes).await?,
            None => Value::Object(None),
        };
        let parameters = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_SALSA20_CHACHA20_POLY1305_PARAMS",
                "[B[B",
                &[new_byte_array(&thread, &nonce).await?, aad],
            )
            .await?;
        let mechanism = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_MECHANISM",
                "JLsun/security/pkcs11/wrapper/CK_SALSA20_CHACHA20_POLY1305_PARAMS;",
                &[Value::Long(16417), parameters],
            )
            .await?;
        let native = NativeMechanism::from_java(&mechanism, false)?;
        assert_eq!(
            { native.mech.ul_parameter_len },
            usize_to_ck_ulong(size_of::<CkSalsa20Chacha20Poly1305Params>())
        );
        assert!(!native.mech.p_parameter.is_null());
        // SAFETY: the mechanism owns the checked parameter structure and both payloads.
        unsafe {
            let raw = native
                .mech
                .p_parameter
                .cast::<CkSalsa20Chacha20Poly1305Params>()
                .read_unaligned();
            assert_eq!({ raw.ul_nonce_len }, 12);
            assert_eq!(std::slice::from_raw_parts(raw.p_nonce, nonce.len()), nonce);
            assert_eq!(
                { raw.ul_aad_len },
                usize_to_ck_ulong(associated.unwrap_or_default().len())
            );
            if let Some(expected) = associated {
                assert!(!raw.p_aad.is_null());
                assert_eq!(
                    std::slice::from_raw_parts(raw.p_aad, expected.len()),
                    expected
                );
            } else {
                assert!(raw.p_aad.is_null());
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn tls_mac_parameters_preserve_the_side_and_requested_length() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    for side in [1, 2] {
        let parameters = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_TLS_MAC_PARAMS",
                "JJJ",
                &[Value::Long(0x250), Value::Long(12), Value::Long(side)],
            )
            .await?;
        let mechanism = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_MECHANISM",
                "JLsun/security/pkcs11/wrapper/CK_TLS_MAC_PARAMS;",
                &[Value::Long(984), parameters],
            )
            .await?;
        let native = NativeMechanism::from_java(&mechanism, false)?;
        assert_eq!(
            { native.mech.ul_parameter_len },
            usize_to_ck_ulong(size_of::<CkTlsMacParams>())
        );
        assert!(!native.mech.p_parameter.is_null());
        // SAFETY: the mechanism owns a TLS MAC structure of the checked size.
        let params = unsafe {
            native
                .mech
                .p_parameter
                .cast::<CkTlsMacParams>()
                .read_unaligned()
        };
        assert_eq!(
            (
                params.prf_hash_mechanism,
                params.ul_mac_length,
                params.ul_server_or_client
            ),
            (0x250, 12, jlong_to_ck_ulong(side))
        );
    }
    Ok(())
}

#[tokio::test]
async fn gcm_uses_the_provider_selected_parameter_layout() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let iv = new_byte_array(&thread, &[0x81; 12]).await?;
    let aad = new_byte_array(&thread, &[7, 8]).await?;
    let params = thread
        .object(
            "sun/security/pkcs11/wrapper/CK_GCM_PARAMS",
            "I[B[B",
            &[Value::Int(128), iv, aad],
        )
        .await?;
    let mechanism = thread
        .object(
            "sun/security/pkcs11/wrapper/CK_MECHANISM",
            "JLsun/security/pkcs11/wrapper/CK_GCM_PARAMS;",
            &[Value::Long(0x1087), params],
        )
        .await?;
    for legacy in [false, true] {
        let native = NativeMechanism::from_java(&mechanism, legacy)?;
        // SAFETY: the mechanism owns both byte arrays and the selected provider layout.
        let (iv, aad, lengths) = unsafe {
            if legacy {
                assert_eq!(
                    { native.mech.ul_parameter_len },
                    usize_to_ck_ulong(size_of::<CkGcmParamsNoIvBits>())
                );
                let gcm = native
                    .mech
                    .p_parameter
                    .cast::<CkGcmParamsNoIvBits>()
                    .read_unaligned();
                (
                    gcm.p_iv,
                    gcm.p_aad,
                    (gcm.ul_iv_len, gcm.ul_aad_len, gcm.ul_tag_bits),
                )
            } else {
                assert_eq!(
                    { native.mech.ul_parameter_len },
                    usize_to_ck_ulong(size_of::<CkGcmParams>())
                );
                let gcm = native
                    .mech
                    .p_parameter
                    .cast::<CkGcmParams>()
                    .read_unaligned();
                assert_eq!({ gcm.ul_iv_bits }, 96);
                (
                    gcm.p_iv,
                    gcm.p_aad,
                    (gcm.ul_iv_len, gcm.ul_aad_len, gcm.ul_tag_bits),
                )
            }
        };
        assert_eq!(lengths, (12, 2, 128));
        // SAFETY: the two input buffers remain owned by native and have the verified lengths.
        unsafe {
            assert_eq!(std::slice::from_raw_parts(iv, 12), &[0x81; 12]);
            assert_eq!(std::slice::from_raw_parts(aad, 2), &[7, 8]);
        }
    }
    Ok(())
}

#[tokio::test]
async fn ccm_preserves_message_and_tag_lengths_without_associated_data() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let nonce = new_byte_array(&thread, &[0xba; 11]).await?;
    let params = thread
        .object(
            "sun/security/pkcs11/wrapper/CK_CCM_PARAMS",
            "I[B[BI",
            &[Value::Int(12), nonce, Value::Object(None), Value::Int(513)],
        )
        .await?;
    let mechanism = thread
        .object(
            "sun/security/pkcs11/wrapper/CK_MECHANISM",
            "JLsun/security/pkcs11/wrapper/CK_CCM_PARAMS;",
            &[Value::Long(0x1088), params],
        )
        .await?;
    let native = NativeMechanism::from_java(&mechanism, false)?;
    assert_eq!(
        { native.mech.ul_parameter_len },
        usize_to_ck_ulong(size_of::<CkCcmParams>())
    );
    // SAFETY: this mechanism owns a CCM parameter structure and its eleven-byte nonce.
    unsafe {
        let ccm = native
            .mech
            .p_parameter
            .cast::<CkCcmParams>()
            .read_unaligned();
        assert_eq!(
            (ccm.ul_data_len, ccm.ul_mac_len, ccm.ul_nonce_len),
            (513, 12, 11)
        );
        assert!(ccm.p_aad.is_null());
        assert_eq!({ ccm.ul_aad_len }, 0);
        assert_eq!(std::slice::from_raw_parts(ccm.p_nonce, 11), &[0xba; 11]);
    }
    Ok(())
}

#[tokio::test]
async fn oaep_retains_binary_labels_and_distinguishes_an_empty_label() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let label = [0, 0x80, 0xff];
    for bytes in [Some(label.as_slice()), None] {
        let params = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_RSA_PKCS_OAEP_PARAMS",
                "",
                &[],
            )
            .await?;
        let data = match bytes {
            Some(bytes) => new_byte_array(&thread, bytes).await?,
            None => Value::Object(None),
        };
        {
            let mut params = params.as_object_mut()?;
            params.set_value("hashAlg", Value::Long(0x250))?;
            params.set_value("mgf", Value::Long(2))?;
            params.set_value("source", Value::Long(1))?;
            params.set_value("pSourceData", data)?;
        }
        let mechanism = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_MECHANISM",
                "J",
                &[Value::Long(9)],
            )
            .await?;
        mechanism.as_object_mut()?.set_value("pParameter", params)?;
        let native = NativeMechanism::from_java(&mechanism, false)?;
        assert_eq!(
            { native.mech.ul_parameter_len },
            usize_to_ck_ulong(size_of::<CkRsaPkcsOaepParams>())
        );
        // SAFETY: the owned OAEP parameter buffer has the size checked above.
        let oaep = unsafe {
            native
                .mech
                .p_parameter
                .cast::<CkRsaPkcsOaepParams>()
                .read_unaligned()
        };
        assert_eq!((oaep.hash_alg, oaep.mgf, oaep.source), (0x250, 2, 1));
        assert_eq!(
            { oaep.ul_source_data_len },
            usize_to_ck_ulong(bytes.map_or(0, <[u8]>::len))
        );
        let owned = native
            .buffers
            .iter()
            .find(|b| b.as_ptr().cast() == oaep.p_source_data.cast_const());
        assert_eq!(owned.map(AsRef::as_ref), bytes);
        assert_eq!(oaep.p_source_data.is_null(), bytes.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn dual_public_key_derivation_uses_distinct_inputs_and_the_private_handle() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    for (class, shared_field, id) in [
        ("CK_ECDH2_DERIVE_PARAMS", "pSharedData", 0x1052),
        ("CK_X9_42_DH2_DERIVE_PARAMS", "pOtherInfo", 0x32),
    ] {
        let params = thread
            .object(&format!("sun/security/pkcs11/wrapper/{class}"), "", &[])
            .await?;
        let shared = new_byte_array(&thread, &[7, 8]).await?;
        let first = new_byte_array(&thread, &[0x80, 2, 3]).await?;
        let second = new_byte_array(&thread, &[0xff, 4, 5, 6]).await?;
        {
            let mut params = params.as_object_mut()?;
            params.set_value("kdf", Value::Long(2))?;
            params.set_value(shared_field, shared)?;
            params.set_value("pPublicData", first)?;
            params.set_value("pPublicData2", second)?;
            params.set_value("ulPrivateDataLen", Value::Long(32))?;
            params.set_value("hPrivateData", Value::Long(0x127))?;
        }
        let mechanism = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_MECHANISM",
                "J",
                &[Value::Long(id)],
            )
            .await?;
        mechanism.as_object_mut()?.set_value("pParameter", params)?;
        let native = NativeMechanism::from_java(&mechanism, false)?;
        assert_eq!(
            { native.mech.ul_parameter_len },
            usize_to_ck_ulong(size_of::<CkEcdh2DeriveParams>())
        );
        // SAFETY: both JDK wrappers use this owned two-public-value parameter layout.
        let params = unsafe {
            native
                .mech
                .p_parameter
                .cast::<CkEcdh2DeriveParams>()
                .read_unaligned()
        };
        assert_eq!(
            (
                params.kdf,
                params.ul_private_data_len,
                params.h_private_data
            ),
            (2, 32, 0x127)
        );
        for (ptr, length, expected) in [
            (
                params.p_shared_data,
                params.ul_shared_data_len,
                &[7u8, 8][..],
            ),
            (
                params.p_public_data,
                params.ul_public_data_len,
                &[0x80, 2, 3][..],
            ),
            (
                params.p_public_data2,
                params.ul_public_data_len2,
                &[0xff, 4, 5, 6][..],
            ),
        ] {
            assert_eq!(length, usize_to_ck_ulong(expected.len()));
            let owned = native
                .buffers
                .iter()
                .find(|b| b.as_ptr() == ptr.cast_const())
                .expect("owned parameter bytes");
            assert_eq!(owned.as_ref(), expected);
        }
    }
    Ok(())
}

#[tokio::test]
async fn hkdf_preserves_salt_source_and_extract_expand_modes() -> Result<()> {
    let (_vm, thread) = crate::test::java25_thread().await?;
    let salt = new_byte_array(&thread, &[0x80, 0xff]).await?;
    let info = new_byte_array(&thread, b"context").await?;
    for (extract, expand, salt_type, salt_bytes, key, info_bytes) in [
        (true, true, 2, salt, 0, info.clone()),
        (true, false, 4, Value::Object(None), 37, Value::Object(None)),
        (false, true, 1, Value::Object(None), 0, info),
    ] {
        let params = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_HKDF_PARAMS",
                "ZZJJ[BJ[B",
                &[
                    Value::from(extract),
                    Value::from(expand),
                    Value::Long(0x250),
                    Value::Long(salt_type),
                    salt_bytes,
                    Value::Long(key),
                    info_bytes,
                ],
            )
            .await?;
        let mechanism = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_MECHANISM",
                "JLsun/security/pkcs11/wrapper/CK_HKDF_PARAMS;",
                &[Value::Long(0x402a), params],
            )
            .await?;
        let native = NativeMechanism::from_java(&mechanism, false)?;
        assert_eq!(
            { native.mech.ul_parameter_len },
            usize_to_ck_ulong(size_of::<CkHkdfParams>())
        );
        assert!(!native.mech.p_parameter.is_null());
        // SAFETY: native owns the HKDF layout and the buffers referenced by its pointers.
        unsafe {
            let p = native
                .mech
                .p_parameter
                .cast::<CkHkdfParams>()
                .read_unaligned();
            assert_eq!(
                (p.b_extract, p.b_expand),
                (u8::from(extract), u8::from(expand))
            );
            assert_eq!({ p.prf_hash_mechanism }, 0x250);
            assert_eq!({ p.ul_salt_type }, jlong_to_ck_ulong(salt_type));
            assert_eq!({ p.h_salt_key }, jlong_to_ck_ulong(key));
            if salt_type == 2 {
                assert!(!p.p_salt.is_null());
                assert_eq!({ p.ul_salt_len }, 2);
                assert_eq!(std::slice::from_raw_parts(p.p_salt, 2), &[0x80, 0xff]);
            } else {
                assert!(p.p_salt.is_null());
                assert_eq!({ p.ul_salt_len }, 0);
            }
            if expand {
                assert!(!p.p_info.is_null());
                assert_eq!({ p.ul_info_len }, 7);
                assert_eq!(std::slice::from_raw_parts(p.p_info, 7), b"context");
            } else {
                assert!(p.p_info.is_null());
                assert_eq!({ p.ul_info_len }, 0);
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn password_based_key_generation_returns_the_provider_iv() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let password = new_char_array(&thread, &[65, 0xe9]).await?;
    let salt = new_byte_array(&thread, &[9, 8, 7]).await?;
    let iv = new_byte_array(&thread, &[0; 8]).await?;
    let params = thread
        .object(
            "sun/security/pkcs11/wrapper/CK_PBE_PARAMS",
            "[C[BJ",
            &[password, salt, Value::Long(1024)],
        )
        .await?;
    params
        .as_object_mut()?
        .set_value("pInitVector", iv.clone())?;
    let mechanism = thread
        .object(
            "sun/security/pkcs11/wrapper/CK_MECHANISM",
            "JLsun/security/pkcs11/wrapper/CK_PBE_PARAMS;",
            &[Value::Long(0x3a9), params],
        )
        .await?;
    let native = NativeMechanism::from_java(&mechanism, false)?;
    assert_eq!(
        { native.mech.ul_parameter_len },
        usize_to_ck_ulong(size_of::<CkPbeParams>())
    );
    // SAFETY: the structure and its password, salt and writable IV belong to the mechanism.
    unsafe {
        let pbe = native
            .mech
            .p_parameter
            .cast::<CkPbeParams>()
            .read_unaligned();
        assert_eq!(
            (pbe.ul_password_len, pbe.ul_salt_len, pbe.ul_iteration),
            (2, 3, 1024)
        );
        assert_eq!(std::slice::from_raw_parts(pbe.p_password, 2), &[65, 0xe9]);
        assert_eq!(std::slice::from_raw_parts(pbe.p_salt, 3), &[9, 8, 7]);
        pbe.p_init_vector
            .copy_from_nonoverlapping([0xa5; 8].as_ptr(), 8);
    }
    native.write_back(&thread, &mechanism).await?;
    assert_eq!(&*iv.as_byte_vec_ref()?, &[-91; 8]);
    Ok(())
}

#[tokio::test]
async fn pbkdf2_keeps_salt_and_password_in_both_cryptoki_layouts() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    for suffix in ["CK_PKCS5_PBKD2_PARAMS", "CK_PKCS5_PBKD2_PARAMS2"] {
        let class = format!("sun/security/pkcs11/wrapper/{suffix}");
        let param = thread
            .object(
                &class,
                "[C[BJJ",
                &[
                    new_char_array(&thread, &[112, 0, 113]).await?,
                    new_byte_array(&thread, &[0x81, 0xff]).await?,
                    Value::Long(4096),
                    Value::Long(4),
                ],
            )
            .await?;
        let mech = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_MECHANISM",
                &format!("JL{class};"),
                &[Value::Long(0x3b0), param],
            )
            .await?;
        let native = NativeMechanism::from_java(&mech, false)?;
        let raw = native.mech.p_parameter;
        assert!(!raw.is_null());
        // Cryptoki's original layout stores a pointer to the length. The revised layout
        // embeds the length itself. Both must keep the exact bytes, including embedded NUL.
        // SAFETY: each parameter block belongs to native and is checked against its declared size.
        let (salt, salt_len, password, password_len, iterations, prf) = unsafe {
            if suffix == "CK_PKCS5_PBKD2_PARAMS" {
                assert_eq!(
                    { native.mech.ul_parameter_len },
                    usize_to_ck_ulong(size_of::<CkPkcs5Pbkd2Params>())
                );
                let p = raw.cast::<CkPkcs5Pbkd2Params>().read_unaligned();
                assert!(!p.ul_password_len.is_null());
                (
                    p.p_salt_source_data,
                    p.ul_salt_source_data_len,
                    p.p_password,
                    p.ul_password_len.read_unaligned(),
                    p.iterations,
                    p.prf,
                )
            } else {
                assert_eq!(
                    { native.mech.ul_parameter_len },
                    usize_to_ck_ulong(size_of::<CkPkcs5Pbkd2Params2>())
                );
                let p = raw.cast::<CkPkcs5Pbkd2Params2>().read_unaligned();
                (
                    p.p_salt_source_data,
                    p.ul_salt_source_data_len,
                    p.p_password,
                    p.ul_password_len,
                    p.iterations,
                    p.prf,
                )
            }
        };
        assert_eq!((salt_len, password_len, iterations, prf), (2, 3, 4096, 4));
        assert!(!salt.is_null() && !password.is_null());
        // SAFETY: the arrays have the verified lengths and remain owned by native.
        unsafe {
            assert_eq!(
                std::slice::from_raw_parts(salt.cast::<u8>(), 2),
                [0x81, 0xff]
            );
            assert_eq!(std::slice::from_raw_parts(password, 3), b"p\0q");
        }
    }
    Ok(())
}

#[tokio::test]
async fn master_key_derivation_returns_the_providers_negotiated_version() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let random = thread
        .object(
            "sun/security/pkcs11/wrapper/CK_SSL3_RANDOM_DATA",
            "[B[B",
            &[
                new_byte_array(&thread, &[0x11; 32]).await?,
                new_byte_array(&thread, &[0x22; 32]).await?,
            ],
        )
        .await?;
    for (suffix, mech_id) in [
        ("CK_SSL3_MASTER_KEY_DERIVE_PARAMS", 0x371),
        ("CK_TLS12_MASTER_KEY_DERIVE_PARAMS", 0x3e0),
    ] {
        let version = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_VERSION",
                "II",
                &[Value::Int(3), Value::Int(1)],
            )
            .await?;
        let class = format!("sun/security/pkcs11/wrapper/{suffix}");
        let mut descriptor = "Lsun/security/pkcs11/wrapper/CK_SSL3_RANDOM_DATA;Lsun/security/pkcs11/wrapper/CK_VERSION;".to_string();
        let mut args = vec![random.clone(), version.clone()];
        if mech_id == 0x3e0 {
            descriptor.push('J');
            args.push(Value::Long(0x250));
        }
        let param = thread.object(&class, &descriptor, &args).await?;
        let mech = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_MECHANISM",
                &format!("JL{class};"),
                &[Value::Long(mech_id), param],
            )
            .await?;
        let native = NativeMechanism::from_java(&mech, false)?;
        let raw = native.mech.p_parameter;
        assert!(!raw.is_null());
        // SAFETY: native owns the correctly sized layout, random data and writable version.
        unsafe {
            let (random, ver) = if mech_id == 0x3e0 {
                assert_eq!(
                    { native.mech.ul_parameter_len },
                    usize_to_ck_ulong(size_of::<CkTls12MasterKeyDeriveParams>())
                );
                let p = raw.cast::<CkTls12MasterKeyDeriveParams>().read_unaligned();
                assert_eq!({ p.prf_hash_mechanism }, 0x250);
                (p.random_info, p.p_version)
            } else {
                assert_eq!(
                    { native.mech.ul_parameter_len },
                    usize_to_ck_ulong(size_of::<CkSsl3MasterKeyDeriveParams>())
                );
                let p = raw.cast::<CkSsl3MasterKeyDeriveParams>().read_unaligned();
                (p.random_info, p.p_version)
            };
            assert_eq!(
                (random.ul_client_random_len, random.ul_server_random_len),
                (32, 32)
            );
            assert!(!random.p_client_random.is_null() && !random.p_server_random.is_null());
            assert_eq!(
                std::slice::from_raw_parts(random.p_client_random, 32),
                [0x11; 32]
            );
            assert_eq!(
                std::slice::from_raw_parts(random.p_server_random, 32),
                [0x22; 32]
            );
            assert!(!ver.is_null());
            let initial = ver.read_unaligned();
            assert_eq!((initial.major, initial.minor), (3, 1));
            ver.write_unaligned(CkVersion { major: 3, minor: 3 });
        }
        native.write_back(&thread, &mech).await?;
        let v = version.as_object_ref()?;
        assert_eq!(v.value("major")?.as_i32()?, 3);
        assert_eq!(v.value("minor")?.as_i32()?, 3);
    }
    Ok(())
}

#[tokio::test]
async fn tls_prf_writeback_uses_provider_output_length() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let seed = new_byte_array(&thread, &[1, 2]).await?;
    let label = new_byte_array(&thread, b"label").await?;
    let output = new_byte_array(&thread, &[7; 4]).await?;
    let params = thread
        .object(
            "sun/security/pkcs11/wrapper/CK_TLS_PRF_PARAMS",
            "[B[B[B",
            &[seed, label, output.clone()],
        )
        .await?;
    let mechanism = thread
        .object(
            "sun/security/pkcs11/wrapper/CK_MECHANISM",
            "JLsun/security/pkcs11/wrapper/CK_TLS_PRF_PARAMS;",
            &[Value::Long(0x378), params],
        )
        .await?;
    let native = NativeMechanism::from_java(&mechanism, false)?;
    assert_eq!(
        { native.mech.ul_parameter_len },
        usize_to_ck_ulong(size_of::<CkTlsPrfParams>())
    );
    // SAFETY: this CK_TLS_PRF_PARAMS owns a four-byte output buffer and a CK_ULONG length.
    unsafe {
        let prf = native
            .mech
            .p_parameter
            .cast::<CkTlsPrfParams>()
            .read_unaligned();
        assert_eq!(({ prf.ul_seed_len }, { prf.ul_label_len }), (2, 5));
        assert_eq!(prf.pul_output_len.read_unaligned(), 4);
        prf.p_output.copy_from_nonoverlapping([9, 8].as_ptr(), 2);
        prf.pul_output_len.write_unaligned(2);
    }
    native.write_back(&thread, &mechanism).await?;
    assert_eq!(&*output.as_byte_vec_ref()?, &[9, 8, 7, 7]);
    Ok(())
}

#[tokio::test]
async fn tls_key_material_writes_handles_and_initialization_vectors() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let random = thread
        .object(
            "sun/security/pkcs11/wrapper/CK_SSL3_RANDOM_DATA",
            "[B[B",
            &[
                new_byte_array(&thread, &[0x41; 32]).await?,
                new_byte_array(&thread, &[0x42; 32]).await?,
            ],
        )
        .await?;
    let params = thread
        .object(
            "sun/security/pkcs11/wrapper/CK_TLS12_KEY_MAT_PARAMS",
            "IIIZLsun/security/pkcs11/wrapper/CK_SSL3_RANDOM_DATA;J",
            &[
                Value::Int(256),
                Value::Int(128),
                Value::Int(16),
                Value::from(false),
                random,
                Value::Long(0x250),
            ],
        )
        .await?;
    let mechanism = thread
        .object(
            "sun/security/pkcs11/wrapper/CK_MECHANISM",
            "JLsun/security/pkcs11/wrapper/CK_TLS12_KEY_MAT_PARAMS;",
            &[Value::Long(0x3e1), params.clone()],
        )
        .await?;
    let native = NativeMechanism::from_java(&mechanism, false)?;
    assert_eq!(
        { native.mech.ul_parameter_len },
        usize_to_ck_ulong(size_of::<CkTls12KeyMatParams>())
    );
    // SAFETY: the typed parameter, returned key material and two-byte IVs are owned
    // by this mechanism for the duration of the simulated provider call.
    unsafe {
        let mat = native
            .mech
            .p_parameter
            .cast::<CkTls12KeyMatParams>()
            .read_unaligned();
        assert_eq!(
            ({ mat.ul_iv_size_in_bits }, { mat.prf_hash_mechanism }),
            (16, 0x250)
        );
        assert_eq!(
            ({ mat.random_info.ul_client_random_len }, {
                mat.random_info.ul_server_random_len
            }),
            (32, 32)
        );
        let mut out = mat.p_returned_key_material.read_unaligned();
        out.h_client_mac_secret = 11;
        out.h_server_mac_secret = 12;
        out.h_client_key = 13;
        out.h_server_key = 14;
        out.p_iv_client.copy_from_nonoverlapping([1, 2].as_ptr(), 2);
        out.p_iv_server.copy_from_nonoverlapping([3, 4].as_ptr(), 2);
        mat.p_returned_key_material.write_unaligned(out);
    }
    native.write_back(&thread, &mechanism).await?;
    let out = params.as_object_ref()?.value("pReturnedKeyMaterial")?;
    let out = out.as_object_ref()?;
    for (field, expected) in [
        ("hClientMacSecret", 11),
        ("hServerMacSecret", 12),
        ("hClientKey", 13),
        ("hServerKey", 14),
    ] {
        assert_eq!(out.value(field)?.as_i64()?, expected, "{field}");
    }
    assert_eq!(&*out.value("pIVClient")?.as_byte_vec_ref()?, &[1, 2]);
    assert_eq!(&*out.value("pIVServer")?.as_byte_vec_ref()?, &[3, 4]);
    Ok(())
}

#[test]
fn test_ck_ulong_special_to_jlong() {
    assert_eq!(ck_ulong_special_to_jlong(CK_UNAVAILABLE_INFORMATION), -1);
    assert_eq!(ck_ulong_special_to_jlong(0), 0);
    assert_eq!(ck_ulong_special_to_jlong(42), 42);
}

async fn load_or_register_pkcs11_class<T: Thread + 'static>(
    thread: &T,
    class_name: &str,
    fields: &[(&str, &str)],
) -> Result<Arc<ristretto_classloader::Class>> {
    if let Ok(class) = thread.class(class_name).await {
        return Ok(class);
    }
    let mut constant_pool = ristretto_classfile::ConstantPool::new();
    let this_class = constant_pool.add_class(class_name)?;
    let super_class = constant_pool.add_class("java/lang/Object")?;
    let mut class_fields = Vec::with_capacity(fields.len());
    for &(name, descriptor) in fields {
        let name_index = constant_pool.add_utf8(name)?;
        let descriptor_index = constant_pool.add_utf8(descriptor)?;
        let field_type = ristretto_classfile::FieldType::parse(descriptor)?;
        class_fields.push(ristretto_classfile::Field {
            access_flags: ristretto_classfile::FieldAccessFlags::PUBLIC,
            name_index,
            descriptor_index,
            field_type,
            attributes: Vec::new(),
        });
    }
    let class_file = ristretto_classfile::ClassFile {
        version: ristretto_classfile::JAVA_17,
        constant_pool,
        access_flags: ristretto_classfile::ClassAccessFlags::PUBLIC,
        this_class,
        super_class,
        fields: class_fields,
        ..Default::default()
    };
    let vm = thread.vm()?;
    let class_loader = vm.class_loader().read().await.clone();
    let class =
        ristretto_classloader::Class::from(Some(Arc::downgrade(&class_loader)), class_file)?;
    class_loader.register(class.clone()).await?;
    Ok(class)
}

#[tokio::test]
async fn mechanism_aes_ctr_pss_and_ecdh1_variants() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let mech_class = thread
        .class("sun/security/pkcs11/wrapper/CK_MECHANISM")
        .await?;
    let make_mech = |id: i64, param: Value| -> Result<Value> {
        let mut obj = ristretto_classloader::Object::new(mech_class.clone())?;
        obj.set_value("mechanism", Value::Long(id))?;
        obj.set_value("pParameter", param)?;
        Ok(Value::from_object(gc, obj))
    };

    let ctr_class = load_or_register_pkcs11_class(
        &thread,
        "sun/security/pkcs11/wrapper/CK_AES_CTR_PARAMS",
        &[("ulCounterBits", "J"), ("cb", "[B")],
    )
    .await?;
    let mut ctr_obj = ristretto_classloader::Object::new(ctr_class)?;
    ctr_obj.set_value("ulCounterBits", Value::Long(128))?;
    ctr_obj.set_value("cb", new_byte_array(&thread, &[1, 2, 3, 4]).await?)?;
    let m_ctr =
        NativeMechanism::from_java(&make_mech(0x1086, Value::from_object(gc, ctr_obj))?, false)?;
    assert_eq!(
        { m_ctr.mech.ul_parameter_len },
        usize_to_ck_ulong(size_of::<CkAesCtrParams>())
    );

    let pss_class = load_or_register_pkcs11_class(
        &thread,
        "sun/security/pkcs11/wrapper/CK_RSA_PKCS_PSS_PARAMS",
        &[("hashAlg", "J"), ("mgf", "J"), ("sLen", "J")],
    )
    .await?;
    let mut pss_obj = ristretto_classloader::Object::new(pss_class)?;
    pss_obj.set_value("hashAlg", Value::Long(0x250))?;
    pss_obj.set_value("mgf", Value::Long(2))?;
    pss_obj.set_value("sLen", Value::Long(32))?;
    let m_pss =
        NativeMechanism::from_java(&make_mech(0x0d, Value::from_object(gc, pss_obj))?, false)?;
    assert_eq!(
        { m_pss.mech.ul_parameter_len },
        usize_to_ck_ulong(size_of::<CkRsaPkcsPssParams>())
    );

    for (class_name, shared_field) in [
        (
            "sun/security/pkcs11/wrapper/CK_ECDH1_DERIVE_PARAMS",
            "pSharedData",
        ),
        (
            "sun/security/pkcs11/wrapper/CK_X9_42_DH1_DERIVE_PARAMS",
            "pOtherInfo",
        ),
    ] {
        let dh_class = load_or_register_pkcs11_class(
            &thread,
            class_name,
            &[("kdf", "J"), (shared_field, "[B"), ("pPublicData", "[B")],
        )
        .await?;
        let mut dh_obj = ristretto_classloader::Object::new(dh_class)?;
        dh_obj.set_value("kdf", Value::Long(1))?;
        dh_obj.set_value(shared_field, new_byte_array(&thread, &[5, 6]).await?)?;
        dh_obj.set_value("pPublicData", new_byte_array(&thread, &[7, 8, 9]).await?)?;
        let m_dh =
            NativeMechanism::from_java(&make_mech(0x1050, Value::from_object(gc, dh_obj))?, false)?;
        assert_eq!(
            { m_dh.mech.ul_parameter_len },
            usize_to_ck_ulong(size_of::<CkEcdh1DeriveParams>())
        );
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "covers remaining CK_MECHANISM and CK_ATTRIBUTE edge variants"
)]
#[tokio::test]
async fn mechanism_and_attribute_edge_variants() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();

    // Null CK_MECHANISM errors on from_java and is a no-op on write_back.
    assert!(NativeMechanism::from_java(&Value::Object(None), false).is_err());

    // Helper to build CK_MECHANISM with arbitrary Object pParameter.
    let mech_class = thread
        .class("sun/security/pkcs11/wrapper/CK_MECHANISM")
        .await?;
    let make_mech = |id: i64, param: Value| -> Result<Value> {
        let mut obj = ristretto_classloader::Object::new(mech_class.clone())?;
        obj.set_value("mechanism", Value::Long(id))?;
        obj.set_value("pParameter", param)?;
        Ok(Value::from_object(gc, obj))
    };

    // Empty byte[], java.lang.Long, CK_VERSION, unknown Object, and int[] parameters.
    let empty_bytes = new_byte_array(&thread, &[]).await?;
    let m_empty = NativeMechanism::from_java(&make_mech(1, empty_bytes)?, false)?;
    assert!(m_empty.mech.p_parameter.is_null());
    m_empty.write_back(&thread, &Value::Object(None)).await?;

    let long_obj = thread
        .object("java/lang/Long", "J", &[Value::Long(99)])
        .await?;
    let m_long = NativeMechanism::from_java(&make_mech(2, long_obj)?, false)?;
    assert_eq!(
        { m_long.mech.ul_parameter_len },
        usize_to_ck_ulong(size_of::<CkUlong>())
    );

    let ver_obj = thread
        .object(
            "sun/security/pkcs11/wrapper/CK_VERSION",
            "II",
            &[Value::Int(3), Value::Int(4)],
        )
        .await?;
    let m_ver = NativeMechanism::from_java(&make_mech(3, ver_obj.clone())?, false)?;
    assert_eq!(
        { m_ver.mech.ul_parameter_len },
        usize_to_ck_ulong(size_of::<CkVersion>())
    );

    let unknown_obj = thread.object("java/lang/Object", "", &[]).await?;
    let m_unk = NativeMechanism::from_java(&make_mech(4, unknown_obj.clone())?, false)?;
    assert!(m_unk.mech.p_parameter.is_null());

    let int_arr = Value::new_object(gc, Reference::from(vec![1i32, 2i32]));
    let m_int_arr = NativeMechanism::from_java(&make_mech(5, int_arr.clone())?, false)?;
    assert!(m_int_arr.mech.p_parameter.is_null());

    // CK_TLS12_EXTENDED_MASTER_KEY_DERIVE_PARAMS with version writeback.
    let emk_class = load_or_register_pkcs11_class(
        &thread,
        "sun/security/pkcs11/wrapper/CK_TLS12_EXTENDED_MASTER_KEY_DERIVE_PARAMS",
        &[
            ("prfHashMechanism", "J"),
            ("pSessionHash", "[B"),
            ("pVersion", "Lsun/security/pkcs11/wrapper/CK_VERSION;"),
        ],
    )
    .await?;
    let mut emk_obj = ristretto_classloader::Object::new(emk_class)?;
    emk_obj.set_value("prfHashMechanism", Value::Long(0x250))?;
    emk_obj.set_value("pSessionHash", new_byte_array(&thread, &[1, 2, 3]).await?)?;
    emk_obj.set_value("pVersion", ver_obj.clone())?;
    let emk_val = Value::from_object(gc, emk_obj);
    let emk_mech = make_mech(0x3e4, emk_val)?;
    let m_emk = NativeMechanism::from_java(&emk_mech, false)?;
    assert_eq!(
        { m_emk.mech.ul_parameter_len },
        usize_to_ck_ulong(size_of::<CkTls12ExtendedMasterKeyDeriveParams>())
    );
    m_emk.write_back(&thread, &emk_mech).await?;

    // CK_SSL3_KEY_MAT_PARAMS (non-TLS12) with null RandomInfo, 0 IV bits, null pReturnedKeyMaterial.
    let ssl3_class = thread
        .class("sun/security/pkcs11/wrapper/CK_SSL3_KEY_MAT_PARAMS")
        .await?;
    let mut ssl3_obj = ristretto_classloader::Object::new(ssl3_class)?;
    ssl3_obj.set_value("ulMacSizeInBits", Value::Long(128))?;
    ssl3_obj.set_value("ulKeySizeInBits", Value::Long(128))?;
    ssl3_obj.set_value("ulIVSizeInBits", Value::Long(0))?;
    ssl3_obj.set_value("bIsExport", Value::from(false))?;
    ssl3_obj.set_value("RandomInfo", Value::Object(None))?;
    ssl3_obj.set_value("pReturnedKeyMaterial", Value::Object(None))?;
    let ssl3_val = Value::from_object(gc, ssl3_obj);
    let ssl3_mech = make_mech(0x372, ssl3_val.clone())?;
    let m_ssl3 = NativeMechanism::from_java(&ssl3_mech, false)?;
    assert_eq!(
        { m_ssl3.mech.ul_parameter_len },
        usize_to_ck_ulong(size_of::<CkSsl3KeyMatParams>())
    );
    m_ssl3.write_back(&thread, &ssl3_mech).await?;
    assert!(
        !ssl3_val
            .as_object_ref()?
            .value("pReturnedKeyMaterial")?
            .is_null()
    );

    // CK_KEY_DERIVATION_STRING_DATA.
    let kdf_class = load_or_register_pkcs11_class(
        &thread,
        "sun/security/pkcs11/wrapper/CK_KEY_DERIVATION_STRING_DATA",
        &[("pData", "[B")],
    )
    .await?;
    let mut kdf_obj = ristretto_classloader::Object::new(kdf_class)?;
    kdf_obj.set_value("pData", new_byte_array(&thread, &[0xAA, 0xBB]).await?)?;
    let m_kdf =
        NativeMechanism::from_java(&make_mech(0x390, Value::from_object(gc, kdf_obj))?, false)?;
    assert_eq!(
        { m_kdf.mech.ul_parameter_len },
        usize_to_ck_ulong(size_of::<CkKeyDerivationStringData>())
    );

    // CK_PBE_PARAMS with char[] IV writeback.
    let pbe_class = thread
        .class("sun/security/pkcs11/wrapper/CK_PBE_PARAMS")
        .await?;
    let mut pbe_obj = ristretto_classloader::Object::new(pbe_class)?;
    let char_iv = new_char_array(&thread, b"ab").await?;
    pbe_obj.set_value("pInitVector", char_iv.clone())?;
    pbe_obj.set_value("pPassword", Value::Object(None))?;
    pbe_obj.set_value("pSalt", Value::Object(None))?;
    pbe_obj.set_value("ulIteration", Value::Long(1000))?;
    let pbe_mech = make_mech(0x380, Value::from_object(gc, pbe_obj))?;
    let m_pbe = NativeMechanism::from_java(&pbe_mech, false)?;
    m_pbe.write_back(&thread, &pbe_mech).await?;
    assert_eq!(char_iv.as_char_vec_ref()?.len(), 2);

    // NativeTemplate edge cases: null, non-array, null pValue, empty byte[], empty nested,
    // Integer, CK_DATE with null fields, unknown Object, and int[].
    assert_eq!(NativeTemplate::from_java(&Value::Object(None))?.len(), 0);
    assert_eq!(NativeTemplate::from_java(&int_arr)?.len(), 0);

    let attr_class = thread
        .class("sun/security/pkcs11/wrapper/CK_ATTRIBUTE")
        .await?;
    let attr_arr_class = thread
        .class("[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;")
        .await?;
    let make_attr = |t: i64, v: Value| -> Result<Value> {
        let mut o = ristretto_classloader::Object::new(attr_class.clone())?;
        o.set_value("type", Value::Long(t))?;
        o.set_value("pValue", v)?;
        Ok(Value::from_object(gc, o))
    };
    let empty_nested = Value::new_object(
        gc,
        Reference::try_from((attr_arr_class.clone(), Vec::<Value>::new()))?,
    );
    let int_obj = thread
        .object("java/lang/Integer", "I", &[Value::Int(7)])
        .await?;
    let date_class = thread.class("sun/security/pkcs11/wrapper/CK_DATE").await?;
    let mut date_obj = ristretto_classloader::Object::new(date_class)?;
    date_obj.set_value("year", Value::Object(None))?;
    date_obj.set_value("month", Value::Object(None))?;
    date_obj.set_value("day", Value::Object(None))?;
    let attrs_val = Value::new_object(
        gc,
        Reference::try_from((
            attr_arr_class,
            vec![
                Value::Object(None),
                make_attr(1, Value::Object(None))?,
                make_attr(2, new_byte_array(&thread, &[]).await?)?,
                make_attr(3, empty_nested)?,
                make_attr(4, int_obj)?,
                make_attr(5, Value::from_object(gc, date_obj))?,
                make_attr(6, unknown_obj)?,
                make_attr(7, int_arr)?,
            ],
        ))?,
    );
    let mut tmpl = NativeTemplate::from_java(&attrs_val)?;
    assert_eq!(tmpl.len(), 7);
    assert!(!tmpl.as_mut_ptr().is_null());
    Ok(())
}
