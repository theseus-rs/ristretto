use crate::com::sun::tools::jdi::shmem::{SharedMemoryState, map_shmem_error};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::{IllegalArgumentException, IoException, NullPointerException};
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method(
    "com/sun/tools/jdi/SharedMemoryConnection.close0(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn close0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let id = parameters.pop_long()?;
    let _ = parameters.pop_reference(); // instance receiver `this`

    let vm = thread.vm()?;
    let state = SharedMemoryState::for_vm(vm.as_ref())?;
    let conn = state.connections.write().remove(&id);
    if let Some(conn) = conn {
        conn.close();
    }
    Ok(None)
}

#[intrinsic_method(
    "com/sun/tools/jdi/SharedMemoryConnection.receiveByte0(J)B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn receive_byte0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let id = parameters.pop_long()?;
    let _ = parameters.pop_reference(); // instance receiver `this`

    let vm = thread.vm()?;
    let state = SharedMemoryState::for_vm(vm.as_ref())?;
    let conn = state
        .connections
        .read()
        .get(&id)
        .cloned()
        .ok_or_else(|| IoException("stream closed".to_string()))?;

    let byte_res = tokio::task::spawn_blocking(move || {
        let mut buf = [0u8; 1];
        conn.receive_bytes(&mut buf).map(|()| buf[0])
    })
    .await
    .map_err(|e| IoException(format!("receiveByte0 join: {e}")))?;

    match byte_res {
        Ok(b) => Ok(Some(Value::Int(i32::from(b.cast_signed())))),
        Err(e) => Err(map_shmem_error(&thread, e).await),
    }
}

#[intrinsic_method(
    "com/sun/tools/jdi/SharedMemoryConnection.receivePacket0(J)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn receive_packet0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let id = parameters.pop_long()?;
    let _ = parameters.pop_reference(); // instance receiver `this`

    let vm = thread.vm()?;
    let state = SharedMemoryState::for_vm(vm.as_ref())?;
    let conn = state
        .connections
        .read()
        .get(&id)
        .cloned()
        .ok_or_else(|| IoException("stream closed".to_string()))?;

    let pkt_res = tokio::task::spawn_blocking(move || conn.receive_packet())
        .await
        .map_err(|e| IoException(format!("receivePacket0 join: {e}")))?;

    match pkt_res {
        Ok(bytes) => {
            let signed: Vec<i8> = bytes.into_iter().map(u8::cast_signed).collect();
            Ok(Some(
                Value::try_new_object_async(vm.garbage_collector(), Reference::from(signed))
                    .await?,
            ))
        }
        Err(e) => Err(map_shmem_error(&thread, e).await),
    }
}

#[intrinsic_method(
    "com/sun/tools/jdi/SharedMemoryConnection.sendByte0(JB)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn send_byte0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let b = parameters.pop_int()?;
    let id = parameters.pop_long()?;
    let _ = parameters.pop_reference(); // instance receiver `this`

    let vm = thread.vm()?;
    let state = SharedMemoryState::for_vm(vm.as_ref())?;
    let conn = state
        .connections
        .read()
        .get(&id)
        .cloned()
        .ok_or_else(|| IoException("stream closed".to_string()))?;

    let byte = u8::try_from(b & 0xFF).unwrap_or(0);
    let send_res = tokio::task::spawn_blocking(move || conn.send_bytes(&[byte]))
        .await
        .map_err(|e| IoException(format!("sendByte0 join: {e}")))?;

    match send_res {
        Ok(()) => Ok(None),
        Err(e) => Err(map_shmem_error(&thread, e).await),
    }
}

#[intrinsic_method(
    "com/sun/tools/jdi/SharedMemoryConnection.sendPacket0(J[B)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn send_packet0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(pkt_obj) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("packet is null".to_string())).into());
    };
    let id = parameters.pop_long()?;
    let _ = parameters.pop_reference(); // instance receiver `this`

    let bytes = pkt_obj.as_bytes()?.to_vec();
    let Some(len_bytes) = bytes.get(..4).and_then(|s| <[u8; 4]>::try_from(s).ok()) else {
        return Err(IllegalArgumentException("JDWP header is incorrect".to_string()).into());
    };
    let declared_len = i32::from_be_bytes(len_bytes);
    if declared_len < 11 || !usize::try_from(declared_len).is_ok_and(|n| n <= bytes.len()) {
        return Err(IllegalArgumentException("JDWP header is incorrect".to_string()).into());
    }

    let vm = thread.vm()?;
    let state = SharedMemoryState::for_vm(vm.as_ref())?;
    let conn = state
        .connections
        .read()
        .get(&id)
        .cloned()
        .ok_or_else(|| IoException("stream closed".to_string()))?;

    let send_res = tokio::task::spawn_blocking(move || conn.send_packet(&bytes))
        .await
        .map_err(|e| IoException(format!("sendPacket0 join: {e}")))?;

    match send_res {
        Ok(()) => Ok(None),
        Err(e) => Err(map_shmem_error(&thread, e).await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_closed_connection_errors() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert!(close0(Arc::clone(&thread), Parameters::new(vec![Value::Long(999)])).is_ok());
        assert!(
            receive_byte0(Arc::clone(&thread), Parameters::new(vec![Value::Long(999)]))
                .await
                .is_err()
        );
        assert!(
            receive_packet0(Arc::clone(&thread), Parameters::new(vec![Value::Long(999)]))
                .await
                .is_err()
        );
        assert!(
            send_byte0(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Long(999), Value::Int(1)])
            )
            .await
            .is_err()
        );
        assert!(
            send_packet0(
                thread,
                Parameters::new(vec![Value::Long(999), Value::Object(None)])
            )
            .await
            .is_err()
        );
        Ok(())
    }
}
