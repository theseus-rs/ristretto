//! JDWP command dispatcher implementing all 18 JDWP command sets.

mod event_request;
mod helpers;
mod objects;
mod threads;
mod types;
mod virtual_machine;

use super::events::EventManager;
use super::ids::IdRegistry;
use super::protocol::{
    CommandPacket, PacketReader, PacketWriter, ReplyPacket, command_set, error_code,
};
use crate::VM;
use crate::jvmti::JvmtiEnv;
use parking_lot::RwLock;
use std::sync::Arc;
use tokio::sync::mpsc;

/// Shared JDWP connection session state accessed by both command handlers and event callbacks.
#[derive(Debug)]
pub(crate) struct JdwpSession {
    pub(crate) vm: Arc<VM>,
    pub(crate) env: JvmtiEnv,
    pub(crate) ids: Arc<IdRegistry>,
    pub(crate) events: Arc<EventManager>,
    pub(crate) outbound_tx: mpsc::UnboundedSender<Vec<u8>>,
    pub(crate) default_stratum: RwLock<Option<String>>,
    pub(crate) include_virtual_threads: bool,
}

/// Outcome of dispatching a single JDWP command packet.
#[derive(Debug)]
pub(crate) struct DispatchOutcome {
    /// Reply packet to write back to the debugger.
    pub(crate) reply: ReplyPacket,
    /// If `true`, terminate this JDWP session cleanly after sending `reply` (`Dispose` / `Exit`).
    pub(crate) close_connection: bool,
    /// Extra packets to flush after sending `reply` (e.g. from `ReleaseEvents`).
    pub(crate) post_packets: Vec<Vec<u8>>,
}

type CmdResult = Result<PacketWriter, u16>;

/// Dispatches an incoming JDWP [`CommandPacket`] to the appropriate command-set handler.
pub(crate) async fn dispatch(session: &Arc<JdwpSession>, packet: CommandPacket) -> DispatchOutcome {
    let mut reader = PacketReader::new(&packet.data);

    // Special lifecycle commands that also close the session or flush held packets.
    if packet.command_set == command_set::VIRTUAL_MACHINE && packet.command == 6 {
        // VirtualMachine.Dispose
        session.events.clear_all(session.vm.jvmti_manager());
        let _ = session.env.resume_all_threads().await;
        return DispatchOutcome {
            reply: ReplyPacket::ok(packet.id, Vec::new()),
            close_connection: true,
            post_packets: Vec::new(),
        };
    }
    if packet.command_set == command_set::VIRTUAL_MACHINE && packet.command == 10 {
        // VirtualMachine.Exit
        let exit_code = reader.read_i32().unwrap_or(0);
        session.vm.request_jdwp_exit(exit_code);
        return DispatchOutcome {
            reply: ReplyPacket::ok(packet.id, Vec::new()),
            close_connection: true,
            post_packets: Vec::new(),
        };
    }
    if packet.command_set == command_set::VIRTUAL_MACHINE && packet.command == 16 {
        // VirtualMachine.ReleaseEvents
        let post_packets = session.events.release_events();
        return DispatchOutcome {
            reply: ReplyPacket::ok(packet.id, Vec::new()),
            close_connection: false,
            post_packets,
        };
    }

    let result = match packet.command_set {
        command_set::VIRTUAL_MACHINE => {
            virtual_machine::handle_virtual_machine(session, packet.command, &mut reader).await
        }
        command_set::REFERENCE_TYPE => {
            types::handle_reference_type(session, packet.command, &mut reader).await
        }
        command_set::CLASS_TYPE => {
            types::handle_class_type(session, packet.command, &mut reader).await
        }
        command_set::ARRAY_TYPE => types::handle_array_type(session, packet.command, &mut reader),
        command_set::INTERFACE_TYPE => {
            types::handle_interface_type(session, packet.command, &mut reader).await
        }
        command_set::METHOD => types::handle_method(session, packet.command, &mut reader),
        command_set::OBJECT_REFERENCE => {
            objects::handle_object_reference(session, packet.command, &mut reader).await
        }
        command_set::STRING_REFERENCE => {
            objects::handle_string_reference(session, packet.command, &mut reader)
        }
        command_set::THREAD_REFERENCE => {
            threads::handle_thread_reference(session, packet.command, &mut reader).await
        }
        command_set::THREAD_GROUP_REFERENCE => {
            threads::handle_thread_group_reference(session, packet.command, &mut reader).await
        }
        command_set::ARRAY_REFERENCE => {
            objects::handle_array_reference(session, packet.command, &mut reader)
        }
        command_set::CLASS_LOADER_REFERENCE => {
            types::handle_class_loader_reference(session, packet.command, &mut reader).await
        }
        command_set::EVENT_REQUEST => {
            event_request::handle_event_request(session, packet.command, &mut reader).await
        }
        command_set::STACK_FRAME => {
            threads::handle_stack_frame(session, packet.command, &mut reader).await
        }
        command_set::CLASS_OBJECT_REFERENCE => {
            types::handle_class_object_reference(session, packet.command, &mut reader).await
        }
        command_set::MODULE_REFERENCE => {
            types::handle_module_reference(session, packet.command, &mut reader)
        }
        _ => Err(error_code::NOT_IMPLEMENTED),
    };

    let reply = match result {
        Ok(writer) => ReplyPacket::ok(packet.id, writer.into_bytes()),
        Err(code) => ReplyPacket::error(packet.id, code),
    };
    DispatchOutcome {
        reply,
        close_connection: false,
        post_packets: Vec::new(),
    }
}
