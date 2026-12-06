pub(crate) mod context;
pub(crate) mod credential;
pub(crate) mod mech;
pub(crate) mod message;
pub(crate) mod name;
#[cfg(not(target_family = "wasm"))]
mod native;
#[cfg(target_family = "wasm")]
mod wasm;

pub use context::*;
pub use credential::*;
pub use mech::*;
pub use message::*;
pub use name::*;

#[cfg(not(target_family = "wasm"))]
use native as ops;
#[cfg(target_family = "wasm")]
use wasm as ops;

use crate::sun::security::jgss::wrapper::ffi::{GssErrorInfo, gss_oid_to_der};
use ristretto_classloader::{Reference, Value};
use ristretto_types::{Error, JavaObject, Result, Thread, VM};
use std::sync::Arc;

fn bytes_to_signed(bytes: &[u8]) -> Vec<i8> {
    bytes.iter().map(|&byte| byte.cast_signed()).collect()
}

fn signed_to_bytes(bytes: &[i8]) -> Vec<u8> {
    bytes.iter().map(|&byte| byte.cast_unsigned()).collect()
}

async fn new_byte_array<T: Thread + 'static>(thread: &Arc<T>, bytes: &[u8]) -> Result<Value> {
    let vm = thread.vm()?;
    Ok(Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::from(bytes_to_signed(bytes)),
    )
    .await?)
}

async fn throw_gss_exception<T: Thread + 'static>(thread: &Arc<T>, err: GssErrorInfo) -> Error {
    let msg_val = match &err.minor_message {
        Some(msg) => match msg.as_str().to_object(thread).await {
            Ok(v) => v,
            Err(e) => return e,
        },
        None => Value::Object(None),
    };
    match thread
        .object(
            "org/ietf/jgss/GSSException",
            "IILjava/lang/String;",
            &[Value::Int(err.java_major), Value::Int(err.minor), msg_val],
        )
        .await
    {
        Ok(ex) => Error::Throwable(ex),
        Err(e) => e,
    }
}

async fn new_java_oid<T: Thread + 'static>(thread: &Arc<T>, oid_body: &[u8]) -> Result<Value> {
    let der = gss_oid_to_der(oid_body);
    let der_val = new_byte_array(thread, &der).await?;
    thread.object("org/ietf/jgss/Oid", "[B", &[der_val]).await
}

fn read_p_mech(receiver: &Value) -> i64 {
    if receiver.is_null() {
        return 0;
    }
    receiver
        .as_object_ref()
        .ok()
        .and_then(|obj| obj.value("pMech").ok())
        .and_then(|v| v.as_i64().ok())
        .unwrap_or(0)
}

#[derive(Debug)]
struct InitContextOutcome {
    new_context_handle: Option<i64>,
    flags: u32,
    lifetime: i32,
    established: bool,
    out_token: Option<Vec<u8>>,
    error: Option<GssErrorInfo>,
}

#[derive(Debug)]
struct AcceptContextOutcome {
    new_context_handle: Option<i64>,
    flags: u32,
    lifetime: i32,
    established: bool,
    src_name_handle: Option<i64>,
    target_name_handle: Option<i64>,
    actual_mech_oid: Option<Vec<u8>>,
    delegated_cred_handle: Option<i64>,
    out_token: Option<Vec<u8>>,
    error: Option<GssErrorInfo>,
}

#[derive(Debug)]
struct UnwrapOutcome {
    plain: Vec<u8>,
    conf_state: bool,
    qop: i32,
    supp_bits: u32,
    minor: i32,
    minor_msg: Option<String>,
}

#[derive(Debug)]
struct VerifyMicOutcome {
    qop: i32,
    supp_bits: u32,
    minor: i32,
    minor_msg: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::Parameters;

    #[tokio::test]
    async fn test_init_invalid_and_zero_handle_checks() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        let r_null = init(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::from(false)]),
        )?
        .expect("bool")
        .as_bool()?;
        assert!(!r_null);

        let missing = "nonexistent_gss_library_ristretto_test"
            .to_object(&thread)
            .await?;
        let r_missing = init(
            thread.clone(),
            Parameters::new(vec![missing, Value::from(false)]),
        )?
        .expect("bool")
        .as_bool()?;
        assert!(!r_missing);

        assert_eq!(
            release_name(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(0)]),
            )
            .await?,
            None
        );
        assert_eq!(
            release_cred(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(0)]),
            )
            .await?,
            Some(Value::Long(0))
        );
        assert_eq!(
            delete_context(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(0)]),
            )
            .await?,
            Some(Value::Long(0))
        );
        assert_eq!(
            compare_name(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(0), Value::Long(0)]),
            )
            .await?,
            Some(Value::from(false))
        );
        assert_eq!(
            get_context_time(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(0)]),
            )
            .await?,
            Some(Value::Int(0))
        );

        let disp_err = display_name(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Long(0)]),
        )
        .await;
        assert!(matches!(disp_err, Err(Error::Throwable(_))));

        let empty_bytes = new_byte_array(&thread, &[]).await?;
        let mic_err = get_mic(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                Value::Int(0),
                empty_bytes.clone(),
            ]),
        )
        .await;
        assert!(matches!(mic_err, Err(Error::Throwable(_))));

        let wrap_err = wrap(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                empty_bytes.clone(),
                Value::Object(None),
            ]),
        )
        .await;
        assert!(matches!(wrap_err, Err(Error::Throwable(_))));

        let unwrap_err = unwrap(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                empty_bytes,
                Value::Object(None),
            ]),
        )
        .await;
        assert!(matches!(unwrap_err, Err(Error::Throwable(_))));
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_macos_live_gss_api_roundtrip() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;

        // Exercise the full Java `SunNativeProvider` + `GSSLibStub` path on the primordial thread
        // so all intrinsic calls share the VM's library-crate `GssState`.
        let krb5_str = "1.2.840.113554.1.2.2".to_object(&thread).await?;
        let krb5_oid = vm
            .object("org/ietf/jgss/Oid", "Ljava/lang/String;", &[krb5_str])
            .await?;
        let stub = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "getInstance(Lorg/ietf/jgss/Oid;)Lsun/security/jgss/wrapper/GSSLibStub;",
                &[krb5_oid],
            )
            .await?
            .expect("stub");
        assert!(!stub.is_null());

        let mechs = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "indicateMechs()[Lorg/ietf/jgss/Oid;",
                &[] as &[Value],
            )
            .await?
            .expect("mechs");
        assert!(!mechs.is_null());

        let name_types = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "inquireNamesForMech()[Lorg/ietf/jgss/Oid;",
                std::slice::from_ref(&stub),
            )
            .await?
            .expect("name types");
        assert!(!name_types.is_null());

        // Import NT_USER_NAME ("1.2.840.113554.1.2.1.1"), display, compare, canonicalize, export, release
        let nt_user_str = "1.2.840.113554.1.2.1.1".to_object(&thread).await?;
        let nt_user_oid = vm
            .object("org/ietf/jgss/Oid", "Ljava/lang/String;", &[nt_user_str])
            .await?;
        let principal_bytes = new_byte_array(&thread, b"alice@EXAMPLE.COM").await?;
        let p_name = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "importName([BLorg/ietf/jgss/Oid;)J",
                &[stub.clone(), principal_bytes, nt_user_oid],
            )
            .await?
            .expect("pName")
            .as_i64()?;
        assert_ne!(p_name, 0);

        let displayed = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "displayName(J)[Ljava/lang/Object;",
                &[stub.clone(), Value::Long(p_name)],
            )
            .await?
            .expect("displayName");
        assert!(!displayed.is_null());

        let equal = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "compareName(JJ)Z",
                &[stub.clone(), Value::Long(p_name), Value::Long(p_name)],
            )
            .await?
            .expect("compareName")
            .as_bool()?;
        assert!(equal);

        let mn = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "canonicalizeName(J)J",
                &[stub.clone(), Value::Long(p_name)],
            )
            .await?
            .expect("canonicalizeName")
            .as_i64()?;
        assert_ne!(mn, 0);

        let exported = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "exportName(J)[B",
                &[stub.clone(), Value::Long(mn)],
            )
            .await?
            .expect("exportName");
        let exp_bytes = signed_to_bytes(&exported.as_byte_vec_ref()?);
        assert!(
            exp_bytes.len() >= 4
                && exp_bytes.first() == Some(&0x04)
                && exp_bytes.get(1) == Some(&0x01),
            "expected RFC 2743 exported name token header 0x04 0x01, got {exp_bytes:?}"
        );

        let _ = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "releaseName(J)V",
                &[stub.clone(), Value::Long(mn)],
            )
            .await?;
        let _ = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "releaseName(J)V",
                &[stub, Value::Long(p_name)],
            )
            .await?;
        Ok(())
    }
}
