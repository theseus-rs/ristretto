//! Indexed field references shared by the synchronous field instructions.

use crate::JavaError::NullPointerException;
use crate::Result;
use crate::field_ref_cache::{ResolvedFieldRef, resolve_field_ref};
use crate::frame::{ExecutionResult, Frame};
use crate::operand_stack::OperandStack;
use ristretto_classfile::attributes::Instruction;
use ristretto_classloader::GcObject;
use std::sync::OnceLock;

impl ResolvedFieldRef {
    fn execute(
        &self,
        frame: &Frame,
        stack: &mut OperandStack,
        instruction: &Instruction,
    ) -> Result<ExecutionResult> {
        if matches!(
            instruction,
            Instruction::Putfield(_) | Instruction::Putstatic(_)
        ) {
            self.check_write(frame)?;
        }
        match instruction {
            Instruction::Getstatic(_) => {
                if let Some(fv) = self.try_get_static_frame(stack.is_unpinned_sync()) {
                    stack.push_frame_value(fv)?;
                } else {
                    stack.push(self.get_static()?)?;
                }
            }
            Instruction::Putstatic(_) => {
                if let Ok(fv) = stack.peek_frame_at(0)
                    && self.try_put_static_primitive(fv)
                {
                    stack.discard(1);
                } else {
                    self.put_static(stack.pop()?)?;
                }
            }
            Instruction::Getfield(_) => {
                let href = stack.pop_heap_ref()?;
                if href.is_null() {
                    return Err(NullPointerException(None).into());
                }
                if let Some(gc) = stack.collector() {
                    if let Some(value) = self.try_get_raw(gc, href) {
                        stack.push_frame_value(value)?;
                        return Ok(ExecutionResult::Continue);
                    }
                    let Some(obj) = GcObject::from_heap_ref_rooted(gc, href) else {
                        return Err(NullPointerException(None).into());
                    };
                    let object = obj.as_object_view()?;
                    stack.push(self.get(&object)?)?;
                } else {
                    return Err(NullPointerException(None).into());
                }
            }
            Instruction::Putfield(_) => {
                let value = stack.pop_frame_value()?;
                let href = stack.pop_heap_ref()?;
                if href.is_null() {
                    return Err(NullPointerException(None).into());
                }
                if let Some(gc) = stack.collector() {
                    if self.try_put_raw(gc, href, value)? {
                        return Ok(ExecutionResult::Continue);
                    }
                    let Some(obj) = GcObject::from_heap_ref_rooted(gc, href) else {
                        return Err(NullPointerException(None).into());
                    };
                    let rooted_val = value.into_value(Some(gc), None);
                    let mut object = obj.as_reference_mut()?;
                    self.put(&mut object, rooted_val)?;
                } else {
                    return Err(NullPointerException(None).into());
                }
            }
            _ => {
                return Err(crate::Error::InternalError(format!(
                    "Expected field instruction: {instruction:?}"
                )));
            }
        }
        Ok(ExecutionResult::Continue)
    }
}

#[expect(
    clippy::inline_always,
    reason = "Merge the synchronous fast path into dispatch to avoid per-instruction result copies"
)]
#[inline(always)]
pub(crate) fn try_field(
    frame: &Frame,
    stack: &mut OperandStack,
    index: u16,
    instruction: &Instruction,
) -> Result<Option<ExecutionResult>> {
    if crate::jvmti::any_field_watches_active() {
        return Ok(None);
    }
    let field_refs = frame.field_refs()?;
    if field_refs.is_invalidated() {
        return Ok(None);
    }
    let Some(resolved) = field_refs.get(index).and_then(OnceLock::get) else {
        return Ok(None);
    };
    resolved.check_kind(matches!(
        instruction,
        Instruction::Getstatic(_) | Instruction::Putstatic(_)
    ))?;
    if resolved.is_static() && !resolved.declaring_class.is_initialized()? {
        return Ok(None);
    }
    resolved.execute(frame, stack, instruction).map(Some)
}

#[expect(
    clippy::too_many_lines,
    reason = "handles field resolution, JVMTI access/modification watchpoints, and execution"
)]
pub(crate) async fn execute_field(
    frame: &Frame,
    stack: &mut OperandStack,
    index: u16,
    instruction: Instruction,
) -> Result<ExecutionResult> {
    let resolved = resolve_field_ref(frame, index).await?;
    resolved.check_kind(matches!(
        instruction,
        Instruction::Getstatic(_) | Instruction::Putstatic(_)
    ))?;
    if matches!(
        instruction,
        Instruction::Putfield(_) | Instruction::Putstatic(_)
    ) {
        resolved.check_write(frame)?;
    }
    if resolved.is_static() && !resolved.declaring_class.is_initialized()? {
        frame
            .thread()?
            .initialize_class(&resolved.declaring_class)
            .await?;
    }
    if crate::jvmti::any_field_watches_active() {
        let thread = frame.thread()?;
        let vm = thread.vm()?;
        let jvmti = vm.jvmti_manager();
        if !thread.is_debug_exempt() && jvmti.has_field_watches() {
            let class_name = resolved.declaring_class.name();
            let field_name = resolved.field_name();
            let thread_state = jvmti.thread_state(thread.id());
            if !thread_state.take_skip_watch_once() {
                match &instruction {
                    Instruction::Getstatic(_) => {
                        if jvmti.is_field_access_watched(class_name, field_name) {
                            jvmti.fire_event(&crate::jvmti::JvmtiEventData::FieldAccess {
                                thread_id: thread.id(),
                                location: crate::jvmti::JvmtiLocation {
                                    class: frame.class().clone(),
                                    method: frame.method().clone(),
                                    bci: frame.program_counter(),
                                },
                                field_class: resolved.declaring_class.clone(),
                                field_name: field_name.to_owned(),
                                object: None,
                            });
                            if thread_state.should_suspend() {
                                thread_state.set_skip_watch_once(true);
                                return Ok(ExecutionResult::ContinueAtInstruction(
                                    frame.instruction_index_raw(),
                                ));
                            }
                        }
                    }
                    Instruction::Getfield(_) => {
                        if jvmti.is_field_access_watched(class_name, field_name) {
                            let receiver = stack.last_values(1)?.into_iter().next();
                            if let Some(obj) = receiver
                                && !obj.is_null()
                            {
                                jvmti.fire_event(&crate::jvmti::JvmtiEventData::FieldAccess {
                                    thread_id: thread.id(),
                                    location: crate::jvmti::JvmtiLocation {
                                        class: frame.class().clone(),
                                        method: frame.method().clone(),
                                        bci: frame.program_counter(),
                                    },
                                    field_class: resolved.declaring_class.clone(),
                                    field_name: field_name.to_owned(),
                                    object: Some(obj),
                                });
                                if thread_state.should_suspend() {
                                    thread_state.set_skip_watch_once(true);
                                    return Ok(ExecutionResult::ContinueAtInstruction(
                                        frame.instruction_index_raw(),
                                    ));
                                }
                            }
                        }
                    }
                    Instruction::Putstatic(_) => {
                        if jvmti.is_field_modification_watched(class_name, field_name)
                            && let Some(new_value) = stack.last_values(1)?.into_iter().next()
                        {
                            jvmti.fire_event(&crate::jvmti::JvmtiEventData::FieldModification {
                                thread_id: thread.id(),
                                location: crate::jvmti::JvmtiLocation {
                                    class: frame.class().clone(),
                                    method: frame.method().clone(),
                                    bci: frame.program_counter(),
                                },
                                field_class: resolved.declaring_class.clone(),
                                field_name: field_name.to_owned(),
                                object: None,
                                new_value,
                            });
                            if thread_state.should_suspend() {
                                thread_state.set_skip_watch_once(true);
                                return Ok(ExecutionResult::ContinueAtInstruction(
                                    frame.instruction_index_raw(),
                                ));
                            }
                        }
                    }
                    Instruction::Putfield(_)
                        if jvmti.is_field_modification_watched(class_name, field_name) =>
                    {
                        let mut iter = stack.last_values(2)?.into_iter();
                        if let (Some(receiver), Some(new_value)) = (iter.next(), iter.next())
                            && !receiver.is_null()
                        {
                            jvmti.fire_event(&crate::jvmti::JvmtiEventData::FieldModification {
                                thread_id: thread.id(),
                                location: crate::jvmti::JvmtiLocation {
                                    class: frame.class().clone(),
                                    method: frame.method().clone(),
                                    bci: frame.program_counter(),
                                },
                                field_class: resolved.declaring_class.clone(),
                                field_name: field_name.to_owned(),
                                object: Some(receiver),
                                new_value,
                            });
                            if thread_state.should_suspend() {
                                thread_state.set_skip_watch_once(true);
                                return Ok(ExecutionResult::ContinueAtInstruction(
                                    frame.instruction_index_raw(),
                                ));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    resolved.execute(frame, stack, &instruction)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jvmti::FieldWatchKey;
    use ristretto_classfile::attributes::Attribute;
    use ristretto_classfile::{
        BaseType, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType, MethodAccessFlags,
    };
    use ristretto_classloader::{Class, Value};
    use std::sync::Arc;

    #[expect(
        clippy::too_many_lines,
        reason = "covers field resolver null, no-gc, unexpected op, and JVMTI field watches"
    )]
    #[tokio::test]
    async fn test_field_resolver_null_no_gc_unexpected_and_jvmti_watches() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("FieldWatchTarget")?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let inst_name = cp.add_utf8("instField")?;
        let stat_name = cp.add_utf8("statField")?;
        let int_desc = cp.add_utf8("I")?;
        let inst_fref = cp.add_field_ref(this_cls, "instField", "I")?;
        let stat_fref = cp.add_field_ref(this_cls, "statField", "I")?;
        let m_name = cp.add_utf8("run")?;
        let m_desc = cp.add_utf8("()V")?;
        let code_name = cp.add_utf8("Code")?;
        let cls = Class::from(
            None,
            ClassFile {
                constant_pool: cp,
                this_class: this_cls,
                super_class: super_cls,
                fields: vec![
                    Field {
                        access_flags: FieldAccessFlags::PUBLIC,
                        name_index: inst_name,
                        descriptor_index: int_desc,
                        field_type: FieldType::Base(BaseType::Int),
                        attributes: Vec::new(),
                    },
                    Field {
                        access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                        name_index: stat_name,
                        descriptor_index: int_desc,
                        field_type: FieldType::Base(BaseType::Int),
                        attributes: Vec::new(),
                    },
                ],
                methods: vec![ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: m_name,
                    descriptor_index: m_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 4,
                        max_locals: 2,
                        code: vec![Instruction::Return],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                }],
                ..Default::default()
            },
        )?;
        let obj_cls = thread.class("java/lang/Object").await?;
        cls.set_parent(Some(obj_cls))?;
        cls.finalize_field_layout()?;
        thread.register_class(cls.clone()).await?;
        let method = cls.try_get_method("run", "()V")?;
        let frame = Frame::new(&Arc::downgrade(&thread), &cls, &method);

        // 1. Direct ResolvedFieldRef::execute error paths: Getfield/Putfield null & no-gc, unexpected op
        let resolved_inst = resolve_field_ref(&frame, inst_fref).await?;
        let mut stack_no_gc = OperandStack::with_max_size(4);
        stack_no_gc.push(Value::Object(None))?;
        assert!(
            resolved_inst
                .execute(&frame, &mut stack_no_gc, &Instruction::Getfield(inst_fref))
                .is_err()
        );
        stack_no_gc.push(Value::Object(None))?;
        stack_no_gc.push_int(5)?;
        assert!(
            resolved_inst
                .execute(&frame, &mut stack_no_gc, &Instruction::Putfield(inst_fref))
                .is_err()
        );
        let obj_gc = GcObject::try_new_instance(gc, &cls)?;
        stack_no_gc.push_heap_ref(obj_gc.heap_ref())?;
        assert!(
            resolved_inst
                .execute(&frame, &mut stack_no_gc, &Instruction::Getfield(inst_fref))
                .is_err()
        );
        stack_no_gc.push_heap_ref(obj_gc.heap_ref())?;
        stack_no_gc.push_int(9)?;
        assert!(
            resolved_inst
                .execute(&frame, &mut stack_no_gc, &Instruction::Putfield(inst_fref))
                .is_err()
        );
        assert!(
            resolved_inst
                .execute(&frame, &mut stack_no_gc, &Instruction::Nop)
                .is_err()
        );

        // 2. Register JVMTI access + modification watches on both static & instance fields and run execute_field
        let jvmti = vm.jvmti_manager();
        let inst_key = FieldWatchKey::new("FieldWatchTarget", "instField");
        let stat_key = FieldWatchKey::new("FieldWatchTarget", "statField");
        jvmti.add_field_access_watch_ref(inst_key.clone());
        jvmti.add_field_modification_watch_ref(inst_key.clone());
        jvmti.add_field_access_watch_ref(stat_key.clone());
        jvmti.add_field_modification_watch_ref(stat_key.clone());

        let mut stack = OperandStack::with_max_size(4);
        let _ = stack.unpin_for_sync(gc);
        // try_field returns Ok(None) while watches are active
        assert!(
            try_field(
                &frame,
                &mut stack,
                stat_fref,
                &Instruction::Getstatic(stat_fref)
            )?
            .is_none()
        );

        // Putstatic, Getstatic, Putfield, Getfield with active JVMTI field watches
        stack.push_int(42)?;
        execute_field(
            &frame,
            &mut stack,
            stat_fref,
            Instruction::Putstatic(stat_fref),
        )
        .await?;
        execute_field(
            &frame,
            &mut stack,
            stat_fref,
            Instruction::Getstatic(stat_fref),
        )
        .await?;
        assert_eq!(stack.pop_int()?, 42);

        stack.push_object(Some(obj_gc.clone()))?;
        stack.push_int(77)?;
        execute_field(
            &frame,
            &mut stack,
            inst_fref,
            Instruction::Putfield(inst_fref),
        )
        .await?;
        stack.push_object(Some(obj_gc))?;
        execute_field(
            &frame,
            &mut stack,
            inst_fref,
            Instruction::Getfield(inst_fref),
        )
        .await?;
        assert_eq!(stack.pop_int()?, 77);

        let _ = jvmti.clear_field_access_watch(&inst_key);
        let _ = jvmti.clear_field_modification_watch(&inst_key);
        let _ = jvmti.clear_field_access_watch(&stat_key);
        let _ = jvmti.clear_field_modification_watch(&stat_key);
        Ok(())
    }
}
