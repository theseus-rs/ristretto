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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jdwp::protocol::{
        FLAGS_NONE, JdwpLocation, event_kind, invoke_options, modifier_kind, suspend_policy, tag,
        type_tag,
    };
    use crate::{ConfigurationBuilder, JavaObject};
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{
        BaseType, ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType,
        JAVA_8, Method, MethodAccessFlags,
    };
    use ristretto_classloader::{ClassPath, ClassPathEntry, Memory, Reference, Value};

    async fn send_cmd(
        session: &Arc<JdwpSession>,
        set: u8,
        cmd: u8,
        writer: PacketWriter,
    ) -> DispatchOutcome {
        dispatch(
            session,
            CommandPacket {
                id: 1,
                flags: FLAGS_NONE,
                command_set: set,
                command: cmd,
                data: writer.into_bytes(),
            },
        )
        .await
    }

    #[expect(
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        reason = "exercises all 18 JDWP command sets including success and error branches"
    )]
    #[tokio::test]
    async fn jdwp_dispatch_all_command_sets_and_error_paths() -> crate::Result<()> {
        // Construct synthetic class bytes with static + instance fields, constructor, static & native methods.
        let mut cp = ConstantPool::new();
        let this_cls = cp.add_class("JdwpTarget")?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let super_ctor = cp.add_method_ref(super_cls, "<init>", "()V")?;
        let code_name = cp.add_utf8("Code")?;
        let src_name = cp.add_utf8("SourceFile")?;
        let src_val = cp.add_utf8("JdwpTarget.java")?;
        let sde_name = cp.add_utf8("SourceDebugExtension")?;
        let sf_name = cp.add_utf8("si")?;
        let if_name = cp.add_utf8("ii")?;
        let i_desc = cp.add_utf8("I")?;
        let init_name = cp.add_utf8("<init>")?;
        let void_desc = cp.add_utf8("()V")?;
        let m_name = cp.add_utf8("calc")?;
        let m_desc = cp.add_utf8("(J)I")?;
        let nat_name = cp.add_utf8("nat")?;
        let cf = ClassFile {
            version: JAVA_8,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            this_class: this_cls,
            super_class: super_cls,
            fields: vec![
                Field {
                    access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                    name_index: sf_name,
                    descriptor_index: i_desc,
                    field_type: FieldType::Base(BaseType::Int),
                    attributes: Vec::new(),
                },
                Field {
                    access_flags: FieldAccessFlags::PUBLIC,
                    name_index: if_name,
                    descriptor_index: i_desc,
                    field_type: FieldType::Base(BaseType::Int),
                    attributes: Vec::new(),
                },
            ],
            methods: vec![
                Method {
                    access_flags: MethodAccessFlags::PUBLIC,
                    name_index: init_name,
                    descriptor_index: void_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 2,
                        max_locals: 1,
                        code: vec![
                            Instruction::Aload_0,
                            Instruction::Invokespecial(super_ctor),
                            Instruction::Return,
                        ],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: m_name,
                    descriptor_index: m_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 2,
                        max_locals: 2,
                        code: vec![Instruction::Iconst_1, Instruction::Ireturn],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::NATIVE,
                    name_index: nat_name,
                    descriptor_index: void_desc,
                    attributes: Vec::new(),
                },
            ],
            attributes: vec![
                Attribute::SourceFile {
                    name_index: src_name,
                    source_file_index: src_val,
                },
                Attribute::SourceDebugExtension {
                    name_index: sde_name,
                    debug_extension: "SMAP".to_owned(),
                },
            ],
            ..Default::default()
        };
        let mut target_bytes = Vec::new();
        cf.to_bytes(&mut target_bytes)?;
        let memory = Memory::new("jdwp-cmd-test");
        memory.add_class(&target_bytes).await?;

        let vm = VM::new(
            ConfigurationBuilder::new()
                .class_path(ClassPath::new(vec![ClassPathEntry::Memory(memory)]))
                .interpreted(true)
                .build()?,
        )
        .await?;
        let thread = vm.primordial_thread().await?;
        let target_cls = thread.class("JdwpTarget").await?;
        let str_cls = thread.class("java/lang/String").await?;
        let obj_inst = thread.object("JdwpTarget", "", &[] as &[Value]).await?;
        let str_val = "jdwp-str".to_object(&thread).await?;
        let thread_obj = thread.java_object().await;

        let (tx, _rx) = mpsc::unbounded_channel();
        let session = Arc::new(JdwpSession {
            vm: Arc::clone(&vm),
            env: vm.jvmti_env(),
            ids: Arc::new(IdRegistry::new()),
            events: Arc::new(EventManager::new()),
            outbound_tx: tx,
            default_stratum: RwLock::new(None),
            include_virtual_threads: true,
        });

        let target_cid = session.ids.reference_type_id(&target_cls);
        let calc_m = target_cls.try_get_method("calc", "(J)I")?;
        let nat_m = target_cls.try_get_method("nat", "()V")?;
        let calc_mid = session.ids.method_id(&target_cls, &calc_m);
        let nat_mid = session.ids.method_id(&target_cls, &nat_m);
        let si_fid = session.ids.field_id(&target_cls, "si");
        let ii_fid = session.ids.field_id(&target_cls, "ii");
        let obj_oid = session.ids.object_id(&obj_inst);
        let str_oid = session.ids.object_id(&str_val);
        let tid_oid = session.ids.thread_object_id(thread.id(), &thread_obj);

        // Set 1: VirtualMachine commands.
        assert_eq!(
            send_cmd(
                &session,
                command_set::VIRTUAL_MACHINE,
                1,
                PacketWriter::new()
            )
            .await
            .reply
            .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_string("LJdwpTarget;");
        assert_eq!(
            send_cmd(&session, command_set::VIRTUAL_MACHINE, 2, w)
                .await
                .reply
                .error_code,
            0
        );
        for cmd in [3, 4, 5, 7, 8, 9, 12, 13, 15, 16, 17, 20, 22] {
            assert_eq!(
                send_cmd(
                    &session,
                    command_set::VIRTUAL_MACHINE,
                    cmd,
                    PacketWriter::new()
                )
                .await
                .reply
                .error_code,
                0
            );
        }
        let mut w = PacketWriter::new();
        w.write_string("hello");
        assert_eq!(
            send_cmd(&session, command_set::VIRTUAL_MACHINE, 11, w)
                .await
                .reply
                .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_i32(1);
        w.write_id(999_999);
        w.write_i32(1);
        assert_eq!(
            send_cmd(&session, command_set::VIRTUAL_MACHINE, 14, w)
                .await
                .reply
                .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_i32(1);
        w.write_id(target_cid);
        w.write_i32(target_bytes.len() as i32);
        w.write_bytes(&target_bytes);
        assert_eq!(
            send_cmd(&session, command_set::VIRTUAL_MACHINE, 18, w)
                .await
                .reply
                .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_string("Kotlin");
        assert_eq!(
            send_cmd(&session, command_set::VIRTUAL_MACHINE, 19, w)
                .await
                .reply
                .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_string("");
        assert_eq!(
            send_cmd(&session, command_set::VIRTUAL_MACHINE, 19, w)
                .await
                .reply
                .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_i32(1);
        w.write_id(target_cid);
        assert_eq!(
            send_cmd(&session, command_set::VIRTUAL_MACHINE, 21, w)
                .await
                .reply
                .error_code,
            0
        );
        assert_eq!(
            send_cmd(
                &session,
                command_set::VIRTUAL_MACHINE,
                99,
                PacketWriter::new()
            )
            .await
            .reply
            .error_code,
            error_code::NOT_IMPLEMENTED
        );

        // Set 2: ReferenceType commands.
        for cmd in [1, 2, 3, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 17, 18, 19] {
            let mut w = PacketWriter::new();
            w.write_id(target_cid);
            let _ = send_cmd(&session, command_set::REFERENCE_TYPE, cmd, w).await;
        }
        let mut w = PacketWriter::new();
        w.write_id(target_cid);
        w.write_i32(1);
        w.write_id(si_fid);
        assert_eq!(
            send_cmd(&session, command_set::REFERENCE_TYPE, 6, w)
                .await
                .reply
                .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_id(target_cid);
        w.write_i32(0);
        assert_eq!(
            send_cmd(&session, command_set::REFERENCE_TYPE, 16, w)
                .await
                .reply
                .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_id(target_cid);
        w.write_i32(-1);
        assert_eq!(
            send_cmd(&session, command_set::REFERENCE_TYPE, 16, w)
                .await
                .reply
                .error_code,
            error_code::ILLEGAL_ARGUMENT
        );
        // NestedTypes on a class with InnerClasses (`java/lang/Thread`).
        let thr_cls = thread.class("java/lang/Thread").await?;
        let mut w = PacketWriter::new();
        w.write_id(session.ids.reference_type_id(&thr_cls));
        let _ = send_cmd(&session, command_set::REFERENCE_TYPE, 8, w).await;
        let mut w = PacketWriter::new();
        w.write_id(target_cid);
        assert_eq!(
            send_cmd(&session, command_set::REFERENCE_TYPE, 99, w)
                .await
                .reply
                .error_code,
            error_code::NOT_IMPLEMENTED
        );

        // Set 3: ClassType commands (Superclass, SetValues, InvokeMethod error, NewInstance error).
        let mut w = PacketWriter::new();
        w.write_id(target_cid);
        assert_eq!(
            send_cmd(&session, command_set::CLASS_TYPE, 1, w)
                .await
                .reply
                .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_id(target_cid);
        w.write_i32(1);
        w.write_id(si_fid);
        w.write_i32(77);
        assert_eq!(
            send_cmd(&session, command_set::CLASS_TYPE, 2, w)
                .await
                .reply
                .error_code,
            0
        );
        // InvokeMethod / NewInstance when thread is not suspended -> THREAD_NOT_SUSPENDED.
        let mut w = PacketWriter::new();
        w.write_id(target_cid);
        w.write_id(tid_oid);
        w.write_id(calc_mid);
        w.write_i32(1);
        w.write_u8(tag::LONG);
        w.write_i64(5);
        w.write_i32(invoke_options::SINGLE_THREADED);
        assert_eq!(
            send_cmd(&session, command_set::CLASS_TYPE, 3, w)
                .await
                .reply
                .error_code,
            error_code::THREAD_NOT_SUSPENDED
        );
        let init_m = target_cls.try_get_method("<init>", "()V")?;
        let init_mid = session.ids.method_id(&target_cls, &init_m);
        let mut w = PacketWriter::new();
        w.write_id(target_cid);
        w.write_id(tid_oid);
        w.write_id(init_mid);
        w.write_i32(0);
        w.write_i32(0);
        assert_eq!(
            send_cmd(&session, command_set::CLASS_TYPE, 4, w)
                .await
                .reply
                .error_code,
            error_code::THREAD_NOT_SUSPENDED
        );
        let mut w = PacketWriter::new();
        w.write_id(target_cid);
        assert_eq!(
            send_cmd(&session, command_set::CLASS_TYPE, 99, w)
                .await
                .reply
                .error_code,
            error_code::NOT_IMPLEMENTED
        );

        // Set 4: ArrayType NewInstance across all primitive + reference array types.
        for arr_name in [
            "[Z",
            "[B",
            "[C",
            "[S",
            "[I",
            "[J",
            "[F",
            "[D",
            "[Ljava/lang/String;",
        ] {
            let ac = thread.class(arr_name).await?;
            let acid = session.ids.reference_type_id(&ac);
            let mut w = PacketWriter::new();
            w.write_id(acid);
            w.write_i32(2);
            assert_eq!(
                send_cmd(&session, command_set::ARRAY_TYPE, 1, w)
                    .await
                    .reply
                    .error_code,
                0
            );
        }
        let mut w = PacketWriter::new();
        w.write_id(target_cid);
        w.write_i32(2);
        assert_eq!(
            send_cmd(&session, command_set::ARRAY_TYPE, 1, w)
                .await
                .reply
                .error_code,
            error_code::INVALID_ARRAY
        );
        assert_eq!(
            send_cmd(&session, command_set::ARRAY_TYPE, 99, PacketWriter::new())
                .await
                .reply
                .error_code,
            error_code::NOT_IMPLEMENTED
        );

        // Set 5: InterfaceType.
        let mut w = PacketWriter::new();
        w.write_id(target_cid);
        w.write_id(tid_oid);
        w.write_id(calc_mid);
        w.write_i32(0);
        w.write_i32(0);
        assert_eq!(
            send_cmd(&session, command_set::INTERFACE_TYPE, 1, w)
                .await
                .reply
                .error_code,
            error_code::THREAD_NOT_SUSPENDED
        );
        assert_eq!(
            send_cmd(
                &session,
                command_set::INTERFACE_TYPE,
                99,
                PacketWriter::new()
            )
            .await
            .reply
            .error_code,
            error_code::NOT_IMPLEMENTED
        );

        // Set 6: Method (LineTable, VariableTable, Bytecodes, IsObsolete, VariableTableWithGeneric + native errors).
        for cmd in [1, 2, 3, 4, 5, 99] {
            let mut w = PacketWriter::new();
            w.write_id(target_cid);
            w.write_id(calc_mid);
            let _ = send_cmd(&session, command_set::METHOD, cmd, w).await;
        }
        for cmd in [1, 2, 3] {
            let mut w = PacketWriter::new();
            w.write_id(target_cid);
            w.write_id(nat_mid);
            let _ = send_cmd(&session, command_set::METHOD, cmd, w).await;
        }

        // Set 9: ObjectReference (ReferenceType, GetValues, SetValues, MonitorInfo, InvokeMethod, Disable/Enable/IsCollected, ReferringObjects).
        for cmd in [1, 5, 7, 8, 9] {
            let mut w = PacketWriter::new();
            w.write_id(obj_oid);
            assert_eq!(
                send_cmd(&session, command_set::OBJECT_REFERENCE, cmd, w)
                    .await
                    .reply
                    .error_code,
                0
            );
        }
        let mut w = PacketWriter::new();
        w.write_id(obj_oid);
        w.write_i32(2);
        w.write_id(ii_fid);
        w.write_id(si_fid);
        assert_eq!(
            send_cmd(&session, command_set::OBJECT_REFERENCE, 2, w)
                .await
                .reply
                .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_id(obj_oid);
        w.write_i32(2);
        w.write_id(ii_fid);
        w.write_i32(12);
        w.write_id(si_fid);
        w.write_i32(34);
        assert_eq!(
            send_cmd(&session, command_set::OBJECT_REFERENCE, 3, w)
                .await
                .reply
                .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_id(obj_oid);
        w.write_id(tid_oid);
        w.write_id(target_cid);
        w.write_id(calc_mid);
        w.write_i32(0);
        w.write_i32(invoke_options::NONVIRTUAL);
        assert_eq!(
            send_cmd(&session, command_set::OBJECT_REFERENCE, 6, w)
                .await
                .reply
                .error_code,
            error_code::THREAD_NOT_SUSPENDED
        );
        let mut w = PacketWriter::new();
        w.write_id(obj_oid);
        w.write_i32(10);
        assert_eq!(
            send_cmd(&session, command_set::OBJECT_REFERENCE, 10, w)
                .await
                .reply
                .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_id(obj_oid);
        w.write_i32(-1);
        assert_eq!(
            send_cmd(&session, command_set::OBJECT_REFERENCE, 10, w)
                .await
                .reply
                .error_code,
            error_code::ILLEGAL_ARGUMENT
        );
        let mut w = PacketWriter::new();
        w.write_id(0);
        assert_eq!(
            send_cmd(&session, command_set::OBJECT_REFERENCE, 1, w)
                .await
                .reply
                .error_code,
            error_code::INVALID_OBJECT
        );

        // Set 10: StringReference.
        let mut w = PacketWriter::new();
        w.write_id(str_oid);
        assert_eq!(
            send_cmd(&session, command_set::STRING_REFERENCE, 1, w)
                .await
                .reply
                .error_code,
            0
        );
        assert_eq!(
            send_cmd(
                &session,
                command_set::STRING_REFERENCE,
                99,
                PacketWriter::new()
            )
            .await
            .reply
            .error_code,
            error_code::NOT_IMPLEMENTED
        );

        // Set 13: ArrayReference across ALL primitive + object array kinds (Length, GetValues, SetValues + errors).
        let gc = vm.garbage_collector();
        let prim_arrays: Vec<(Value, Vec<u8>)> = vec![
            (Value::new_object(gc, Reference::from(vec![true, false])), {
                let mut b = PacketWriter::new();
                b.write_bool(false);
                b.into_bytes()
            }),
            (Value::new_object(gc, Reference::from(vec![1i8, 2i8])), {
                let mut b = PacketWriter::new();
                b.write_i8(9);
                b.into_bytes()
            }),
            (Value::new_object(gc, Reference::from(vec!['a', 'b'])), {
                let mut b = PacketWriter::new();
                b.write_u16(67);
                b.into_bytes()
            }),
            (Value::new_object(gc, Reference::from(vec![1i16, 2i16])), {
                let mut b = PacketWriter::new();
                b.write_i16(9);
                b.into_bytes()
            }),
            (Value::new_object(gc, Reference::from(vec![1i32, 2i32])), {
                let mut b = PacketWriter::new();
                b.write_i32(9);
                b.into_bytes()
            }),
            (Value::new_object(gc, Reference::from(vec![1i64, 2i64])), {
                let mut b = PacketWriter::new();
                b.write_i64(9);
                b.into_bytes()
            }),
            (
                Value::new_object(gc, Reference::from(vec![1.0f32, 2.0f32])),
                {
                    let mut b = PacketWriter::new();
                    b.write_f32(3.0);
                    b.into_bytes()
                },
            ),
            (
                Value::new_object(gc, Reference::from(vec![1.0f64, 2.0f64])),
                {
                    let mut b = PacketWriter::new();
                    b.write_f64(3.0);
                    b.into_bytes()
                },
            ),
        ];
        for (arr_val, set_bytes) in prim_arrays {
            let aid = session.ids.object_id(&arr_val);
            let mut w = PacketWriter::new();
            w.write_id(aid);
            assert_eq!(
                send_cmd(&session, command_set::ARRAY_REFERENCE, 1, w)
                    .await
                    .reply
                    .error_code,
                0
            );
            let mut w = PacketWriter::new();
            w.write_id(aid);
            w.write_i32(0);
            w.write_i32(2);
            assert_eq!(
                send_cmd(&session, command_set::ARRAY_REFERENCE, 2, w)
                    .await
                    .reply
                    .error_code,
                0
            );
            let mut w = PacketWriter::new();
            w.write_id(aid);
            w.write_i32(0);
            w.write_i32(1);
            w.write_bytes(&set_bytes);
            assert_eq!(
                send_cmd(&session, command_set::ARRAY_REFERENCE, 3, w)
                    .await
                    .reply
                    .error_code,
                0
            );
        }
        // Reference array + OOB error.
        let ref_arr_cls = thread.class("[Ljava/lang/String;").await?;
        let ref_arr = Value::Object(Some(
            ristretto_classloader::GcObject::try_new_reference_array(gc, &ref_arr_cls, 1)?,
        ));
        let ref_aid = session.ids.object_id(&ref_arr);
        let mut w = PacketWriter::new();
        w.write_id(ref_aid);
        w.write_i32(0);
        w.write_i32(1);
        assert_eq!(
            send_cmd(&session, command_set::ARRAY_REFERENCE, 2, w)
                .await
                .reply
                .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_id(ref_aid);
        w.write_i32(0);
        w.write_i32(5);
        assert_eq!(
            send_cmd(&session, command_set::ARRAY_REFERENCE, 2, w)
                .await
                .reply
                .error_code,
            error_code::INVALID_INDEX
        );

        // Set 11: ThreadReference (all commands + suspend/resume/frames/stop/interrupt/earlyReturn).
        for cmd in [1, 4, 5, 8, 9, 11, 12, 13, 15] {
            let mut w = PacketWriter::new();
            w.write_id(tid_oid);
            assert_eq!(
                send_cmd(&session, command_set::THREAD_REFERENCE, cmd, w)
                    .await
                    .reply
                    .error_code,
                0
            );
        }
        // Frames & FrameCount while unsuspended -> THREAD_NOT_SUSPENDED.
        let mut w = PacketWriter::new();
        w.write_id(tid_oid);
        w.write_i32(0);
        w.write_i32(-1);
        assert_eq!(
            send_cmd(&session, command_set::THREAD_REFERENCE, 6, w)
                .await
                .reply
                .error_code,
            error_code::THREAD_NOT_SUSPENDED
        );
        let mut w = PacketWriter::new();
        w.write_id(tid_oid);
        assert_eq!(
            send_cmd(&session, command_set::THREAD_REFERENCE, 7, w)
                .await
                .reply
                .error_code,
            error_code::THREAD_NOT_SUSPENDED
        );
        // Suspend -> Frames -> FrameCount -> Stop -> ForceEarlyReturn -> Resume.
        let mut w = PacketWriter::new();
        w.write_id(tid_oid);
        assert_eq!(
            send_cmd(&session, command_set::THREAD_REFERENCE, 2, w)
                .await
                .reply
                .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_id(tid_oid);
        w.write_i32(0);
        w.write_i32(0);
        assert_eq!(
            send_cmd(&session, command_set::THREAD_REFERENCE, 6, w)
                .await
                .reply
                .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_id(tid_oid);
        assert_eq!(
            send_cmd(&session, command_set::THREAD_REFERENCE, 7, w)
                .await
                .reply
                .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_id(tid_oid);
        w.write_id(obj_oid);
        let _ = send_cmd(&session, command_set::THREAD_REFERENCE, 10, w).await;
        let mut w = PacketWriter::new();
        w.write_id(tid_oid);
        w.write_u8(tag::VOID);
        let _ = send_cmd(&session, command_set::THREAD_REFERENCE, 14, w).await;
        let mut w = PacketWriter::new();
        w.write_id(tid_oid);
        assert_eq!(
            send_cmd(&session, command_set::THREAD_REFERENCE, 3, w)
                .await
                .reply
                .error_code,
            0
        );
        // Non-thread object returns ZOMBIE for Status and fallback name for Name.
        let mut w = PacketWriter::new();
        w.write_id(obj_oid);
        assert_eq!(
            send_cmd(&session, command_set::THREAD_REFERENCE, 4, w)
                .await
                .reply
                .error_code,
            0
        );
        let mut w = PacketWriter::new();
        w.write_id(obj_oid);
        assert_eq!(
            send_cmd(&session, command_set::THREAD_REFERENCE, 1, w)
                .await
                .reply
                .error_code,
            0
        );

        // Set 12: ThreadGroupReference.
        let tg = helpers::read_thread_group_value(&thread_obj);
        if let Some(tg_val) = tg {
            let tg_oid = session.ids.object_id(&tg_val);
            for cmd in [1, 2, 3, 99] {
                let mut w = PacketWriter::new();
                w.write_id(tg_oid);
                let _ = send_cmd(&session, command_set::THREAD_GROUP_REFERENCE, cmd, w).await;
            }
        }

        // Set 14: ClassLoaderReference (bootstrap 0 + invalid).
        let mut w = PacketWriter::new();
        w.write_id(0);
        assert_eq!(
            send_cmd(&session, command_set::CLASS_LOADER_REFERENCE, 1, w)
                .await
                .reply
                .error_code,
            0
        );
        assert_eq!(
            send_cmd(
                &session,
                command_set::CLASS_LOADER_REFERENCE,
                99,
                PacketWriter::new()
            )
            .await
            .reply
            .error_code,
            error_code::NOT_IMPLEMENTED
        );

        // Set 15: EventRequest across all event kinds + Clear + ClearAllBreakpoints.
        let mut w = PacketWriter::new();
        w.write_u8(event_kind::BREAKPOINT);
        w.write_u8(suspend_policy::EVENT_THREAD);
        w.write_i32(1);
        w.write_u8(modifier_kind::LOCATION_ONLY);
        w.write_location(&JdwpLocation {
            type_tag: type_tag::CLASS,
            class_id: target_cid,
            method_id: calc_mid,
            index: 0,
        });
        assert_eq!(
            send_cmd(&session, command_set::EVENT_REQUEST, 1, w)
                .await
                .reply
                .error_code,
            0
        );
        // Breakpoint without location -> INVALID_LOCATION.
        let mut w = PacketWriter::new();
        w.write_u8(event_kind::BREAKPOINT);
        w.write_u8(suspend_policy::NONE);
        w.write_i32(0);
        assert_eq!(
            send_cmd(&session, command_set::EVENT_REQUEST, 1, w)
                .await
                .reply
                .error_code,
            error_code::INVALID_LOCATION
        );
        // SingleStep + FieldAccess + FieldModification + simple event kinds.
        let mut w = PacketWriter::new();
        w.write_u8(event_kind::SINGLE_STEP);
        w.write_u8(suspend_policy::EVENT_THREAD);
        w.write_i32(1);
        w.write_u8(modifier_kind::STEP);
        w.write_id(tid_oid);
        w.write_i32(0); // step_size::MIN
        w.write_i32(0); // step_depth::INTO
        let _ = send_cmd(&session, command_set::EVENT_REQUEST, 1, w).await;

        for kind in [event_kind::FIELD_ACCESS, event_kind::FIELD_MODIFICATION] {
            let mut w = PacketWriter::new();
            w.write_u8(kind);
            w.write_u8(suspend_policy::NONE);
            w.write_i32(1);
            w.write_u8(modifier_kind::FIELD_ONLY);
            w.write_id(target_cid);
            w.write_id(ii_fid);
            assert_eq!(
                send_cmd(&session, command_set::EVENT_REQUEST, 1, w)
                    .await
                    .reply
                    .error_code,
                0
            );
        }
        for kind in [
            event_kind::CLASS_PREPARE,
            event_kind::CLASS_LOAD,
            event_kind::EXCEPTION,
            event_kind::EXCEPTION_CATCH,
            event_kind::METHOD_ENTRY,
            event_kind::METHOD_EXIT,
            event_kind::METHOD_EXIT_WITH_RETURN_VALUE,
            event_kind::THREAD_START,
            event_kind::THREAD_DEATH,
            event_kind::VM_DEATH,
            event_kind::CLASS_UNLOAD,
        ] {
            let mut w = PacketWriter::new();
            w.write_u8(kind);
            w.write_u8(suspend_policy::NONE);
            w.write_i32(0);
            assert_eq!(
                send_cmd(&session, command_set::EVENT_REQUEST, 1, w)
                    .await
                    .reply
                    .error_code,
                0
            );
        }
        let mut w = PacketWriter::new();
        w.write_u8(255);
        w.write_u8(suspend_policy::NONE);
        w.write_i32(0);
        assert_eq!(
            send_cmd(&session, command_set::EVENT_REQUEST, 1, w)
                .await
                .reply
                .error_code,
            error_code::INVALID_EVENT_TYPE
        );
        let mut w = PacketWriter::new();
        w.write_u8(event_kind::CLASS_LOAD);
        w.write_i32(1);
        assert_eq!(
            send_cmd(&session, command_set::EVENT_REQUEST, 2, w)
                .await
                .reply
                .error_code,
            0
        );
        assert_eq!(
            send_cmd(&session, command_set::EVENT_REQUEST, 3, PacketWriter::new())
                .await
                .reply
                .error_code,
            0
        );
        assert_eq!(
            send_cmd(
                &session,
                command_set::EVENT_REQUEST,
                99,
                PacketWriter::new()
            )
            .await
            .reply
            .error_code,
            error_code::NOT_IMPLEMENTED
        );

        // Set 16: StackFrame with a live frame containing all 9 JDWP value tags + SetValues + ThisObject!
        {
            use crate::jdwp::protocol::tag;
            use ristretto_classfile::{
                ClassAccessFlags, ClassFile, ConstantPool, JAVA_21, MethodAccessFlags,
                attributes::{Attribute, Instruction},
            };
            use ristretto_classloader::Class;
            let mut cp = ConstantPool::default();
            let this_c = cp.add_class("JdwpStackFrameHost")?;
            let super_c = cp.add_class("java/lang/Object")?;
            let mn = cp.add_utf8("locals")?;
            let md = cp.add_utf8("()V")?;
            let ci = cp.add_utf8("Code")?;
            let sf_cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_21,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    constant_pool: cp,
                    this_class: this_c,
                    super_class: super_c,
                    methods: vec![Method {
                        access_flags: MethodAccessFlags::PUBLIC,
                        name_index: mn,
                        descriptor_index: md,
                        attributes: vec![Attribute::Code {
                            name_index: ci,
                            max_stack: 2,
                            max_locals: 12,
                            code: vec![Instruction::Return],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    }],
                    ..Default::default()
                },
            )?;
            let sf_m = sf_cls.try_get_method("locals", "()V")?;
            let s_obj = "slot-val".to_object(&thread).await?;
            {
                let mut stack = thread.stack_for_test().write();
                let frame = stack.take_frame(thread.weak_self(), &sf_cls, &sf_m);
                let mut state = stack.take_state();
                state.locals.reset([], 12);
                state.locals.set(0, s_obj.clone())?;
                state.locals.set(1, Value::Int(1))?; // BOOLEAN
                state.locals.set(2, Value::Int(2))?; // BYTE
                state.locals.set(3, Value::Int(65))?; // CHAR
                state.locals.set(4, Value::Int(300))?; // SHORT
                state.locals.set(5, Value::Int(42))?; // INT
                state.locals.set(6, Value::Long(123_456))?; // LONG (2 slots: 6, 7)
                state.locals.set(8, Value::Float(1.5))?; // FLOAT
                state.locals.set(9, Value::Double(2.5))?; // DOUBLE (2 slots: 9, 10)
                state.locals.set(11, s_obj)?; // OBJECT
                stack.push_materialized_reg_frame(frame, state, 0, true);
            }

            let frame_gen = vm
                .jvmti_manager()
                .thread_state(thread.id())
                .frame_generation();
            let fr_id = session.ids.frame_id(thread.id(), 0, frame_gen);

            // StackFrame.GetValues across all 9 tags!
            let mut w = PacketWriter::new();
            w.write_id(tid_oid);
            w.write_id(fr_id);
            let slots: [(i32, u8); 9] = [
                (1, tag::BOOLEAN),
                (2, tag::BYTE),
                (3, tag::CHAR),
                (4, tag::SHORT),
                (5, tag::INT),
                (6, tag::LONG),
                (8, tag::FLOAT),
                (9, tag::DOUBLE),
                (11, tag::OBJECT),
            ];
            w.write_i32(i32::try_from(slots.len()).unwrap_or(0));
            for (slot, sig_tag) in slots {
                w.write_i32(slot);
                w.write_u8(sig_tag);
            }
            assert_eq!(
                send_cmd(&session, command_set::STACK_FRAME, 1, w)
                    .await
                    .reply
                    .error_code,
                0
            );
            // StackFrame.SetValues + ThisObject + PopFrames + unknown command.
            let mut ws = PacketWriter::new();
            ws.write_id(tid_oid);
            ws.write_id(fr_id);
            ws.write_i32(1);
            ws.write_i32(5);
            ws.write_u8(tag::INT);
            ws.write_i32(99);
            let _ = send_cmd(&session, command_set::STACK_FRAME, 2, ws).await;
            for cmd in [3, 4, 99] {
                let mut w2 = PacketWriter::new();
                w2.write_id(tid_oid);
                w2.write_id(fr_id);
                let _ = send_cmd(&session, command_set::STACK_FRAME, cmd, w2).await;
            }
            thread.stack_for_test().write().entries.clear();
        }

        // ThreadReference.OwnedMonitors with an actually held monitor!
        {
            let obj_cls = thread.class("java/lang/Object").await?;
            let mon_val = Value::from_object(
                vm.garbage_collector(),
                ristretto_classloader::Object::new(obj_cls)?,
            );
            if let Value::Object(Some(mon_gc)) = &mon_val {
                let _ = thread.try_enter_monitor(mon_gc)?;
                let mut w = PacketWriter::new();
                w.write_id(tid_oid);
                let _ = send_cmd(&session, command_set::THREAD_REFERENCE, 8, w).await;
                let mut w2 = PacketWriter::new();
                w2.write_id(tid_oid);
                let _ = send_cmd(&session, command_set::THREAD_REFERENCE, 13, w2).await;
                thread.exit_monitor(mon_gc)?;
            }
        }

        // Set 17: ClassObjectReference (both direct lookup and name-field fallback + invalid object).
        let mirror = str_cls.to_object(&thread).await?;
        let mirror_oid = session.ids.object_id(&mirror);
        let mut w = PacketWriter::new();
        w.write_id(mirror_oid);
        assert_eq!(
            send_cmd(&session, command_set::CLASS_OBJECT_REFERENCE, 1, w)
                .await
                .reply
                .error_code,
            0
        );
        // Unknown / non-Class object hits INVALID_OBJECT / Class.name fallback!
        let plain_str = "not-a-class".to_object(&thread).await?;
        let plain_oid = session.ids.object_id(&plain_str);
        let mut w_bad = PacketWriter::new();
        w_bad.write_id(plain_oid);
        assert_eq!(
            send_cmd(&session, command_set::CLASS_OBJECT_REFERENCE, 1, w_bad)
                .await
                .reply
                .error_code,
            error_code::INVALID_OBJECT
        );
        assert_eq!(
            send_cmd(
                &session,
                command_set::CLASS_OBJECT_REFERENCE,
                99,
                PacketWriter::new()
            )
            .await
            .reply
            .error_code,
            error_code::NOT_IMPLEMENTED
        );

        // Set 18: ModuleReference.
        if let Some(m_obj) = vm.module_system().boot_unnamed_module() {
            let m_oid = session.ids.object_id(&m_obj);
            for cmd in [1, 2, 99] {
                let mut w = PacketWriter::new();
                w.write_id(m_oid);
                let _ = send_cmd(&session, command_set::MODULE_REFERENCE, cmd, w).await;
            }
        }

        // Unknown command set + helpers::read_untagged_by_tag invalid tag + VirtualMachine.Dispose.
        let mut bad_tag_reader = PacketReader::new(&[0u8; 8]);
        assert_eq!(
            helpers::read_untagged_by_tag(&mut bad_tag_reader, 255, &session.ids),
            Err(error_code::INVALID_TAG)
        );
        assert_eq!(
            send_cmd(&session, 250, 1, PacketWriter::new())
                .await
                .reply
                .error_code,
            error_code::NOT_IMPLEMENTED
        );
        let dispose_out = send_cmd(
            &session,
            command_set::VIRTUAL_MACHINE,
            6,
            PacketWriter::new(),
        )
        .await;
        assert!(dispose_out.close_connection);
        Ok(())
    }
}
