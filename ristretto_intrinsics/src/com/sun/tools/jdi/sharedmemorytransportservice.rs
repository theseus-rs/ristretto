use crate::com::sun::tools::jdi::shmem::{
    SharedMemoryState, accept_connection, attach_connection, map_shmem_error, pop_non_null_string,
    start_listening,
};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::IoException;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "com/sun/tools/jdi/SharedMemoryTransportService.accept0(JJ)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn accept0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let timeout = parameters.pop_long()?;
    let id = parameters.pop_long()?;
    let _ = parameters.pop_reference(); // instance receiver `this`

    let vm = thread.vm()?;
    let state = SharedMemoryState::for_vm(vm.as_ref())?;
    let transport = state
        .transports
        .read()
        .get(&id)
        .cloned()
        .ok_or_else(|| IoException("transport is not listening".to_string()))?;

    let conn = tokio::task::spawn_blocking(move || accept_connection(&transport, timeout))
        .await
        .map_err(|e| IoException(format!("accept0 join: {e}")))?;
    let conn = match conn {
        Ok(c) => c,
        Err(e) => return Err(map_shmem_error(&thread, e).await),
    };
    let conn_id = state.alloc_id();
    state.connections.write().insert(conn_id, conn);
    Ok(Some(Value::Long(conn_id)))
}

#[intrinsic_method(
    "com/sun/tools/jdi/SharedMemoryTransportService.attach0(Ljava/lang/String;J)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn attach0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let timeout = parameters.pop_long()?;
    let address_ref = parameters.pop_reference()?;
    let _ = parameters.pop_reference(); // instance receiver `this`
    let address = pop_non_null_string(address_ref, "address")?;

    let vm = thread.vm()?;
    let state = SharedMemoryState::for_vm(vm.as_ref())?;
    let conn = tokio::task::spawn_blocking(move || attach_connection(&address, timeout))
        .await
        .map_err(|e| IoException(format!("attach0 join: {e}")))?;
    let conn = match conn {
        Ok(c) => c,
        Err(e) => return Err(map_shmem_error(&thread, e).await),
    };
    let conn_id = state.alloc_id();
    state.connections.write().insert(conn_id, conn);
    Ok(Some(Value::Long(conn_id)))
}

#[intrinsic_method(
    "com/sun/tools/jdi/SharedMemoryTransportService.initialize()V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn initialize<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ = parameters.pop_reference(); // instance receiver `this`
    let vm = thread.vm()?;
    let _ = SharedMemoryState::for_vm(vm.as_ref())?;
    Ok(None)
}

#[intrinsic_method(
    "com/sun/tools/jdi/SharedMemoryTransportService.name(J)Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let id = parameters.pop_long()?;
    let _ = parameters.pop_reference(); // instance receiver `this`

    let vm = thread.vm()?;
    let state = SharedMemoryState::for_vm(vm.as_ref())?;
    let addr_name = state
        .transports
        .read()
        .get(&id)
        .map(|t| t.name.clone())
        .ok_or_else(|| IoException("shmemBase_name failed".to_string()))?;
    Ok(Some(addr_name.to_object(&thread).await?))
}

#[intrinsic_method(
    "com/sun/tools/jdi/SharedMemoryTransportService.startListening0(Ljava/lang/String;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn start_listening0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address_ref = parameters.pop_reference()?;
    let _ = parameters.pop_reference(); // instance receiver `this`
    let requested = match address_ref {
        Some(obj) => Some(obj.as_object_view()?.as_string()?),
        None => None,
    };

    let vm = thread.vm()?;
    let state = SharedMemoryState::for_vm(vm.as_ref())?;
    let transport = match start_listening(requested) {
        Ok(t) => t,
        Err(e) => return Err(map_shmem_error(&thread, e).await),
    };
    let id = state.alloc_id();
    state.transports.write().insert(id, transport);
    Ok(Some(Value::Long(id)))
}

#[intrinsic_method(
    "com/sun/tools/jdi/SharedMemoryTransportService.stopListening0(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn stop_listening0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let id = parameters.pop_long()?;
    let _ = parameters.pop_reference(); // instance receiver `this`

    let vm = thread.vm()?;
    let state = SharedMemoryState::for_vm(vm.as_ref())?;
    let Some(transport) = state.transports.write().remove(&id) else {
        return Err(IoException("transport is not listening".to_string()).into());
    };
    transport.stop();
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::com::sun::tools::jdi::sharedmemoryconnection::{
        close0, receive_byte0, receive_packet0, send_byte0, send_packet0,
    };
    use ristretto_classloader::Reference;
    use ristretto_types::VM;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_shmem_transport_full_round_trip() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        assert!(initialize(Arc::clone(&thread), Parameters::default())?.is_none());

        let addr_str = format!("ristretto_jdi_{}", std::process::id());
        let addr_val = addr_str.as_str().to_object(&thread).await?;
        let listen_id =
            start_listening0(Arc::clone(&thread), Parameters::new(vec![addr_val.clone()]))
                .await?
                .expect("listen id")
                .as_i64()?;
        assert!(listen_id > 0);

        let resolved_name = name(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Long(listen_id)]),
        )
        .await?
        .expect("name")
        .as_string()?;
        assert_eq!(resolved_name, addr_str);

        // Concurrent accept0 + attach0 across two tasks
        let t_server = Arc::clone(&thread);
        let t_client = Arc::clone(&thread);
        let (server_res, client_res) = tokio::join!(
            accept0(
                t_server,
                Parameters::new(vec![Value::Long(listen_id), Value::Long(5_000)])
            ),
            attach0(
                t_client,
                Parameters::new(vec![addr_val, Value::Long(5_000)])
            ),
        );
        let server_id = server_res?.expect("server conn").as_i64()?;
        let client_id = client_res?.expect("client conn").as_i64()?;

        // Byte handshake (`"JDWP-Handshake"`)
        let handshake = b"JDWP-Handshake";
        for &b in handshake {
            send_byte0(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Long(client_id), Value::Int(i32::from(b))]),
            )
            .await?;
            let got = receive_byte0(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Long(server_id)]),
            )
            .await?
            .expect("byte")
            .as_i32()?;
            assert_eq!(got, i32::from(b.cast_signed()));
        }

        // Large JDWP packet (> 5000B ring buffer to exercise wrap-around & backpressure)
        let payload_len = 8192usize;
        let total = 11 + payload_len;
        let mut pkt = vec![0u8; total];
        pkt[0..4].copy_from_slice(&i32::try_from(total).unwrap_or(0).to_be_bytes());
        pkt[4..8].copy_from_slice(&42i32.to_be_bytes());
        pkt[8] = 0x80; // reply flag
        pkt[9..11].copy_from_slice(&7u16.to_be_bytes()); // error code 7
        for (i, slot) in pkt.iter_mut().skip(11).enumerate() {
            *slot = u8::try_from(i & 0xFF).unwrap_or(0);
        }
        let signed: Vec<i8> = pkt.iter().map(|b| b.cast_signed()).collect();
        let pkt_val = Value::new_object(vm.garbage_collector(), Reference::from(signed));

        let ts = Arc::clone(&thread);
        let tr = Arc::clone(&thread);
        let (send_r, recv_r) = tokio::join!(
            send_packet0(ts, Parameters::new(vec![Value::Long(server_id), pkt_val])),
            receive_packet0(tr, Parameters::new(vec![Value::Long(client_id)])),
        );
        send_r?;
        let got_pkt = recv_r?.expect("packet");
        let got_bytes: Vec<u8> = got_pkt
            .as_byte_vec_ref()?
            .iter()
            .map(|b| b.cast_unsigned())
            .collect();
        assert_eq!(got_bytes, pkt);

        close0(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Long(client_id)]),
        )?;
        close0(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Long(server_id)]),
        )?;
        stop_listening0(thread, Parameters::new(vec![Value::Long(listen_id)]))?;
        Ok(())
    }
}
