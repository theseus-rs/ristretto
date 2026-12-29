//! In-process JDWP debugger agent loop bridging JVMTI events and JDWP wire commands over
//! `dt_socket` (non-WASM targets).

use super::commands::{self, JdwpSession};
use super::events::EventManager;
use super::ids::IdRegistry;
use super::protocol::{CommandPacket, command_set, suspend_policy};
use super::transport::{self, JdwpConnection};
use crate::Result;
use crate::VM;
use crate::jvmti::{
    JvmtiCapabilities, JvmtiEvent, JvmtiEventCallbacks, JvmtiEventData, JvmtiPhase,
};
use parking_lot::RwLock;
use ristretto_types::JdwpOptions;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, mpsc};

/// Starts the in-process JDWP debugger agent according to `options`.
///
/// In `server=y` mode, the listening TCP socket is bound synchronously before returning so
/// [`VM::jdwp_address`] is immediately populated (including when port `0` is requested). If
/// `suspend=y`, the primordial thread is pre-suspended and the JDWP start gate is armed so
/// `VM::invoke_main` waits until the debugger connects and receives `VMStart`.
///
/// # Errors
/// Returns an error if binding/connecting the configured transport fails.
pub(crate) async fn start_agent(vm: Arc<VM>, options: JdwpOptions) -> Result<()> {
    let jvmti = vm.jvmti_manager().clone();
    let timeout = options.timeout.map(Duration::from_millis);

    if options.server {
        let listener = transport::bind_listener(&options).await?;
        jvmti.set_jdwp_address(Some(listener.local_addr()));

        if options.suspend {
            jvmti.jdwp_start_gate().arm();
            jvmti.suspend_all_threads(&[1]);
        }

        let vm_bg = vm.clone();
        let options_bg = options.clone();
        let handle = tokio::spawn(async move {
            let mut is_initial = true;
            loop {
                if vm_bg.jvmti_manager().is_shutting_down()
                    || vm_bg.jvmti_manager().phase() == JvmtiPhase::Dead
                    || vm_bg.exit_code().is_some()
                {
                    vm_bg.jvmti_manager().jdwp_start_gate().release();
                    break;
                }
                let accept_timeout = if is_initial { timeout } else { None };
                match listener.accept(accept_timeout).await {
                    Ok(conn) => {
                        run_session(vm_bg.clone(), options_bg.clone(), conn, is_initial).await;
                        is_initial = false;
                    }
                    Err(error) => {
                        tracing::debug!("JDWP accept terminated: {error}");
                        if is_initial && options_bg.suspend {
                            vm_bg.jvmti_manager().jdwp_start_gate().release();
                            vm_bg.jvmti_manager().resume_all_threads(&[1]);
                        }
                        if vm_bg.jvmti_manager().is_shutting_down()
                            || vm_bg.exit_code().is_some()
                            || accept_timeout.is_some()
                        {
                            break;
                        }
                    }
                }
            }
        });
        jvmti.set_jdwp_task(handle.abort_handle());
    } else {
        let conn = transport::connect_client(&options).await?;
        if options.suspend {
            jvmti.jdwp_start_gate().arm();
            jvmti.suspend_all_threads(&[1]);
        }

        let vm_bg = vm.clone();
        let options_bg = options.clone();
        let handle = tokio::spawn(async move {
            run_session(vm_bg, options_bg, conn, true).await;
        });
        jvmti.set_jdwp_task(handle.abort_handle());
    }

    Ok(())
}

/// Returns `true` for JDWP commands that execute user Java bytecode on a suspended thread and
/// therefore must not block the command reader loop while awaiting completion.
const fn is_invoke_command(packet: &CommandPacket) -> bool {
    matches!(
        (packet.command_set, packet.command),
        (command_set::CLASS_TYPE, 3 | 4)
            | (command_set::INTERFACE_TYPE, 1)
            | (command_set::OBJECT_REFERENCE, 6)
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "manages complete JDWP session lifecycle, event callbacks, packet loop, and teardown"
)]
async fn run_session(
    vm: Arc<VM>,
    options: JdwpOptions,
    conn: JdwpConnection,
    is_initial_session: bool,
) {
    let (mut reader, mut writer) = conn.split();
    let jvmti = vm.jvmti_manager().clone();
    let env = vm.jvmti_env();
    let _ = env.add_capabilities(JvmtiCapabilities::potential());

    let ids = Arc::new(IdRegistry::new());
    let events = Arc::new(EventManager::new());
    let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let vm_death_triggered = Arc::new(AtomicBool::new(false));
    let vm_death_notify = Arc::new(Notify::new());

    // Pre-register every live thread so event packets can always resolve thread ObjectIDs.
    {
        let handles = vm.thread_handles().read().await;
        for (&tid, handle) in handles.iter() {
            let obj = handle.thread.java_object().await;
            if !obj.is_null() {
                ids.thread_object_id(tid, &obj);
            }
        }
    }
    let primordial_thread_obj_id = ids.object_id_for_thread_id(1).unwrap_or(0);

    // Wire JVMTI event callbacks -> JDWP Event.Composite packets.
    {
        let vm_cb = Arc::downgrade(&vm);
        let jvmti_cb = jvmti.clone();
        let ids_cb = ids.clone();
        let events_cb = events.clone();
        let tx_cb = outbound_tx.clone();
        let death_flag_cb = vm_death_triggered.clone();
        let death_cb = vm_death_notify.clone();
        env.set_event_callbacks(JvmtiEventCallbacks::with_handler(move |event| {
            handle_jvmti_event(
                event,
                &vm_cb,
                &jvmti_cb,
                &ids_cb,
                &events_cb,
                &tx_cb,
                &death_flag_cb,
                &death_cb,
            );
        }));
    }

    // Always observe ThreadStart (so newly spawned threads get registered in `ids`) and VmDeath.
    let _ = env.set_event_notification_mode(true, JvmtiEvent::ThreadStart, None);
    let _ = env.set_event_notification_mode(true, JvmtiEvent::VmDeath, None);

    let writer_task = tokio::spawn(async move {
        while let Some(packet_bytes) = outbound_rx.recv().await {
            if let Err(error) = writer.write_packet(&packet_bytes).await {
                tracing::debug!("JDWP writer stopped: {error}");
                break;
            }
        }
    });

    // Send initial unsolicited VM_START packet and release `invoke_main` into its suspend loop.
    if is_initial_session {
        let start_policy = if options.suspend {
            suspend_policy::ALL
        } else {
            suspend_policy::NONE
        };
        let vm_start = events.build_vm_start_packet(start_policy, primordial_thread_obj_id);
        let _ = outbound_tx.send(vm_start);
        jvmti.jdwp_start_gate().release();
    }

    let session = Arc::new(JdwpSession {
        vm: vm.clone(),
        env: env.clone(),
        ids: ids.clone(),
        events: events.clone(),
        outbound_tx: outbound_tx.clone(),
        default_stratum: RwLock::new(None),
        include_virtual_threads: options.include_virtual_threads,
    });

    let mut invoke_tasks: Vec<tokio::task::AbortHandle> = Vec::new();
    let mut graceful_close = false;

    loop {
        if vm_death_triggered.load(Ordering::Acquire) {
            graceful_close = true;
            break;
        }
        let raw = tokio::select! {
            res = reader.read_packet() => {
                match res {
                    Ok(Some(bytes)) => bytes,
                    Ok(None) => break,
                    Err(error) => {
                        tracing::debug!("JDWP reader error: {error}");
                        break;
                    }
                }
            }
            () = vm_death_notify.notified() => {
                graceful_close = true;
                break;
            }
        };

        let cmd = match CommandPacket::decode(&raw) {
            Ok(packet) => packet,
            Err(error) => {
                tracing::debug!("Ignoring malformed JDWP command packet: {error}");
                continue;
            }
        };

        tracing::debug!(
            id = cmd.id,
            set = cmd.command_set,
            command = cmd.command,
            len = cmd.data.len(),
            "JDWP recv command"
        );

        if is_invoke_command(&cmd) {
            let session_clone = session.clone();
            let handle = tokio::spawn(async move {
                let cmd_id = cmd.id;
                let cmd_set = cmd.command_set;
                let cmd_num = cmd.command;
                let outcome = commands::dispatch(&session_clone, cmd).await;
                tracing::debug!(
                    id = cmd_id,
                    set = cmd_set,
                    command = cmd_num,
                    error = outcome.reply.error_code,
                    len = outcome.reply.data.len(),
                    "JDWP send invoke reply"
                );
                let _ = session_clone.outbound_tx.send(outcome.reply.encode());
                for extra in outcome.post_packets {
                    let _ = session_clone.outbound_tx.send(extra);
                }
            });
            invoke_tasks.push(handle.abort_handle());
            invoke_tasks.retain(|h| !h.is_finished());
            continue;
        }

        let cmd_id = cmd.id;
        let cmd_set = cmd.command_set;
        let cmd_num = cmd.command;
        let outcome = commands::dispatch(&session, cmd).await;
        tracing::debug!(
            id = cmd_id,
            set = cmd_set,
            command = cmd_num,
            error = outcome.reply.error_code,
            len = outcome.reply.data.len(),
            "JDWP send reply"
        );
        let _ = outbound_tx.send(outcome.reply.encode());
        for extra in outcome.post_packets {
            let _ = outbound_tx.send(extra);
        }
        if outcome.close_connection {
            graceful_close = true;
            break;
        }
    }

    // Cancel any still-running background invoke tasks, detach the callback sender, and flush
    // all queued packets (including `Dispose` reply or `VM_DEATH`) before closing the socket.
    for handle in invoke_tasks {
        handle.abort();
    }
    env.set_event_callbacks(JvmtiEventCallbacks::default());
    drop(session);
    drop(outbound_tx);
    let _ = writer_task.await;

    // Tear down session state and resume threads if the debugger disconnected unexpectedly.
    events.clear_all(&jvmti);
    if !graceful_close && !jvmti.is_shutting_down() && vm.exit_code().is_none() {
        let _ = env.resume_all_threads().await;
    }
    env.dispose();
    ids.clear();
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal JDWP event bridge forwards shared session handles"
)]
fn handle_jvmti_event(
    event: &JvmtiEventData,
    vm_weak: &std::sync::Weak<VM>,
    jvmti: &Arc<crate::jvmti::JvmtiManager>,
    ids: &Arc<IdRegistry>,
    events: &Arc<EventManager>,
    outbound_tx: &mpsc::UnboundedSender<Vec<u8>>,
    vm_death_triggered: &Arc<AtomicBool>,
    vm_death_notify: &Arc<Notify>,
) {
    // Keep thread ID -> ObjectID registry up to date on every thread start.
    match event {
        JvmtiEventData::ThreadStart {
            thread_id,
            thread_object,
        } => {
            if !thread_object.is_null() {
                ids.thread_object_id(*thread_id, thread_object);
            }
        }
        JvmtiEventData::VirtualThreadStart { virtual_thread, .. } => {
            if !virtual_thread.is_null() {
                let _ = ids.object_id(virtual_thread);
            }
        }
        JvmtiEventData::VmDeath => {
            let (policy, matched) = events.match_event(event, ids, jvmti);
            let req_ids: Vec<i32> = matched.into_iter().map(|(id, _)| id).collect();
            tracing::debug!(policy, ?req_ids, "JDWP send VM_DEATH");
            let packet = events.build_vm_death_packet(policy, &req_ids);
            let _ = outbound_tx.send(packet);
            if policy == suspend_policy::NONE {
                vm_death_triggered.store(true, Ordering::Release);
                vm_death_notify.notify_one();
            }
            return;
        }
        _ => {}
    }

    let (policy, matched) = events.match_event(event, ids, jvmti);
    if matched.is_empty() {
        return;
    }

    // Apply suspend policy BEFORE sending the JDWP event packet so any immediate debugger query
    // observes the thread(s) as suspended.
    match policy {
        suspend_policy::EVENT_THREAD => {
            if let Some(tid) = event.thread_id() {
                jvmti.thread_state(tid).increment_suspend();
            }
        }
        suspend_policy::ALL => {
            let mut thread_ids = Vec::new();
            if let Some(vm) = vm_weak.upgrade()
                && let Some(handles) = vm.thread_handles().try_read_sync()
            {
                thread_ids.extend(handles.keys().copied());
            }
            if let Some(tid) = event.thread_id()
                && !thread_ids.contains(&tid)
            {
                thread_ids.push(tid);
            }
            jvmti.suspend_all_threads(&thread_ids);
        }
        _ => {}
    }

    let thread_object_id = match event {
        JvmtiEventData::ThreadStart {
            thread_id,
            thread_object,
        }
        | JvmtiEventData::ThreadEnd {
            thread_id,
            thread_object,
        } => {
            if thread_object.is_null() {
                ids.object_id_for_thread_id(*thread_id).unwrap_or(0)
            } else {
                ids.thread_object_id(*thread_id, thread_object)
            }
        }
        JvmtiEventData::VirtualThreadStart { virtual_thread, .. }
        | JvmtiEventData::VirtualThreadEnd { virtual_thread, .. } => ids.object_id(virtual_thread),
        _ => event
            .thread_id()
            .and_then(|tid| ids.object_id_for_thread_id(tid))
            .unwrap_or(0),
    };

    tracing::debug!(
        event = ?event.event_kind(),
        policy,
        matched = ?matched,
        thread_object_id,
        "JDWP send composite event"
    );
    let packet = events.build_composite_packet(policy, &matched, event, ids, thread_object_id);
    if let Some(to_send) = events.maybe_hold(packet) {
        let _ = outbound_tx.send(to_send);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConfigurationBuilder;
    use crate::jdwp::protocol::{FLAGS_NONE, JDWP_HANDSHAKE, PacketWriter, event_kind};
    use ristretto_classloader::Value;
    use ristretto_types::JdwpTransport;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    #[expect(
        clippy::too_many_lines,
        reason = "exercises server/client JDWP agent lifecycle and JVMTI event forwarding"
    )]
    #[tokio::test]
    async fn agent_start_server_client_and_handle_jvmti_events() -> Result<()> {
        assert!(is_invoke_command(&CommandPacket {
            id: 1,
            flags: FLAGS_NONE,
            command_set: command_set::CLASS_TYPE,
            command: 3,
            data: Vec::new(),
        }));
        assert!(is_invoke_command(&CommandPacket {
            id: 1,
            flags: FLAGS_NONE,
            command_set: command_set::OBJECT_REFERENCE,
            command: 6,
            data: Vec::new(),
        }));
        assert!(!is_invoke_command(&CommandPacket {
            id: 1,
            flags: FLAGS_NONE,
            command_set: command_set::VIRTUAL_MACHINE,
            command: 1,
            data: Vec::new(),
        }));

        // Start agent in server=y, suspend=n mode and talk JDWP over TCP.
        let vm = VM::new(ConfigurationBuilder::default().interpreted(true).build()?).await?;
        let thread = vm.primordial_thread().await?;
        start_agent(
            Arc::clone(&vm),
            JdwpOptions {
                transport: JdwpTransport::Socket,
                address: Some("127.0.0.1:0".to_owned()),
                server: true,
                suspend: false,
                quiet: true,
                timeout: Some(2000),
                include_virtual_threads: true,
                ..JdwpOptions::default()
            },
        )
        .await?;
        let addr = vm
            .jvmti_manager()
            .jdwp_address()
            .ok_or_else(|| crate::Error::InternalError("missing jdwp address".to_owned()))?;

        let mut stream = TcpStream::connect(addr)
            .await
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;
        stream
            .write_all(JDWP_HANDSHAKE)
            .await
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;
        let mut hs = [0u8; 14];
        stream
            .read_exact(&mut hs)
            .await
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;
        assert_eq!(&hs, JDWP_HANDSHAKE);

        // Read unsolicited VM_START packet.
        let mut len_buf = [0u8; 4];
        stream
            .read_exact(&mut len_buf)
            .await
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;
        let vm_start_len = usize::try_from(u32::from_be_bytes(len_buf)).unwrap_or(11);
        let mut rest = vec![0u8; vm_start_len.saturating_sub(4)];
        stream
            .read_exact(&mut rest)
            .await
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;

        // Send a malformed command (reply flag set -> ignored), a Version command, an invoke command
        // (hits async invoke_tasks branch), and Dispose!
        let malformed_reply = [0, 0, 0, 11, 0, 0, 0, 1, 0x80, 0, 0];
        stream
            .write_all(&malformed_reply)
            .await
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;

        let version_cmd = CommandPacket {
            id: 2,
            flags: FLAGS_NONE,
            command_set: command_set::VIRTUAL_MACHINE,
            command: 1,
            data: Vec::new(),
        };
        stream
            .write_all(&version_cmd.encode())
            .await
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;
        stream
            .read_exact(&mut len_buf)
            .await
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;
        let ver_len = usize::try_from(u32::from_be_bytes(len_buf)).unwrap_or(11);
        let mut ver_body = vec![0u8; ver_len.saturating_sub(4)];
        stream
            .read_exact(&mut ver_body)
            .await
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;

        let invoke_cmd = CommandPacket {
            id: 3,
            flags: FLAGS_NONE,
            command_set: command_set::CLASS_TYPE,
            command: 3,
            data: PacketWriter::new().into_bytes(),
        };
        stream
            .write_all(&invoke_cmd.encode())
            .await
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;
        stream
            .read_exact(&mut len_buf)
            .await
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;
        let inv_len = usize::try_from(u32::from_be_bytes(len_buf)).unwrap_or(11);
        let mut inv_body = vec![0u8; inv_len.saturating_sub(4)];
        stream
            .read_exact(&mut inv_body)
            .await
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;

        let dispose_cmd = CommandPacket {
            id: 4,
            flags: FLAGS_NONE,
            command_set: command_set::VIRTUAL_MACHINE,
            command: 6,
            data: Vec::new(),
        };
        stream
            .write_all(&dispose_cmd.encode())
            .await
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;
        stream
            .read_exact(&mut len_buf)
            .await
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;
        let disp_len = usize::try_from(u32::from_be_bytes(len_buf)).unwrap_or(11);
        let mut disp_body = vec![0u8; disp_len.saturating_sub(4)];
        stream
            .read_exact(&mut disp_body)
            .await
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;
        drop(stream);

        // Exercise `handle_jvmti_event` directly for ThreadStart, ThreadEnd, VirtualThreadStart/End,
        // Breakpoint (EVENT_THREAD & ALL suspend policies), and VmDeath.
        let jvmti = vm.jvmti_manager().clone();
        let ids = Arc::new(IdRegistry::new());
        let events = Arc::new(EventManager::new());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let death_flag = Arc::new(AtomicBool::new(false));
        let death_notify = Arc::new(Notify::new());
        let vm_weak = Arc::downgrade(&vm);
        let thread_obj = thread.java_object().await;

        let _ = events.insert_request(
            event_kind::THREAD_START,
            suspend_policy::NONE,
            vec![],
            None,
            None,
            None,
        );
        let _ = events.insert_request(
            event_kind::THREAD_DEATH,
            suspend_policy::EVENT_THREAD,
            vec![],
            None,
            None,
            None,
        );
        let _ = events.insert_request(
            event_kind::BREAKPOINT,
            suspend_policy::ALL,
            vec![],
            None,
            None,
            None,
        );

        handle_jvmti_event(
            &JvmtiEventData::ThreadStart {
                thread_id: 1,
                thread_object: thread_obj.clone(),
            },
            &vm_weak,
            &jvmti,
            &ids,
            &events,
            &tx,
            &death_flag,
            &death_notify,
        );
        handle_jvmti_event(
            &JvmtiEventData::ThreadEnd {
                thread_id: 1,
                thread_object: Value::Object(None),
            },
            &vm_weak,
            &jvmti,
            &ids,
            &events,
            &tx,
            &death_flag,
            &death_notify,
        );
        handle_jvmti_event(
            &JvmtiEventData::VirtualThreadStart {
                carrier_thread_id: 1,
                virtual_thread: thread_obj.clone(),
            },
            &vm_weak,
            &jvmti,
            &ids,
            &events,
            &tx,
            &death_flag,
            &death_notify,
        );
        handle_jvmti_event(
            &JvmtiEventData::VirtualThreadEnd {
                carrier_thread_id: 1,
                virtual_thread: thread_obj,
            },
            &vm_weak,
            &jvmti,
            &ids,
            &events,
            &tx,
            &death_flag,
            &death_notify,
        );
        let obj_cls = thread.class("java/lang/Object").await?;
        let obj_m = obj_cls.try_get_method("<init>", "()V")?;
        handle_jvmti_event(
            &JvmtiEventData::Breakpoint {
                thread_id: 1,
                location: crate::jvmti::JvmtiLocation {
                    class: obj_cls,
                    method: obj_m,
                    bci: 0,
                },
            },
            &vm_weak,
            &jvmti,
            &ids,
            &events,
            &tx,
            &death_flag,
            &death_notify,
        );
        handle_jvmti_event(
            &JvmtiEventData::VmDeath,
            &vm_weak,
            &jvmti,
            &ids,
            &events,
            &tx,
            &death_flag,
            &death_notify,
        );
        assert!(death_flag.load(Ordering::Acquire));
        assert!(rx.try_recv().is_ok());

        // Exercise `start_agent` in `server=n` client mode.
        let vm2 = VM::new(ConfigurationBuilder::default().interpreted(true).build()?).await?;
        let _ = vm2.primordial_thread().await?;
        let dbg_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;
        let dbg_addr = dbg_listener
            .local_addr()
            .map_err(|e| crate::Error::InternalError(e.to_string()))?;
        let dbg_task = tokio::spawn(async move {
            let (mut s, _) = dbg_listener.accept().await?;
            s.write_all(JDWP_HANDSHAKE).await?;
            let mut ack = [0u8; 14];
            s.read_exact(&mut ack).await?;
            Ok::<(), std::io::Error>(())
        });
        start_agent(
            Arc::clone(&vm2),
            JdwpOptions {
                transport: JdwpTransport::Socket,
                address: Some(dbg_addr.to_string()),
                server: false,
                suspend: true,
                quiet: true,
                timeout: Some(2000),
                include_virtual_threads: false,
                ..JdwpOptions::default()
            },
        )
        .await?;
        let _ = dbg_task.await;
        vm2.jvmti_manager().shutdown();
        vm.jvmti_manager().shutdown();
        Ok(())
    }
}
