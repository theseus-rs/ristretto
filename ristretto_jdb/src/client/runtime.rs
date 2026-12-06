//! JDWP client commands for `ObjectReference` (9), `StringReference` (10), `ThreadReference` (11),
//! `ThreadGroupReference` (12), `ArrayReference` (13), `ClassLoaderReference` (14),
//! `EventRequest` (15), `StackFrame` (16), `ClassObjectReference` (17), and `ModuleReference` (18).

use super::JdwpClient;
use super::types::{
    FrameInfo, InvokeResult, MonitorInfo, MonitorStackDepthInfo, NestedTypeInfo,
    ThreadGroupChildren, ThreadStatusInfo, read_nested_type_list, read_tagged_value_list,
};
use crate::error::Result;
use crate::protocol::{
    CommandSet, EventKind, EventModifier, InvokeOptions, PacketReader, PacketWriter, SuspendPolicy,
    Tag, TaggedObjectId, TaggedValue, ThreadStatus, TypeTag, UntaggedValue,
};

impl JdwpClient {
    // -------------------------------------------------------------------------
    // Command Set 9: ObjectReference
    // -------------------------------------------------------------------------

    /// `ObjectReference.ReferenceType` (9, 1).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn object_reference_type(&self, object_id: u64) -> Result<(TypeTag, u64)> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(object_id)?;
        let reply = self.send_command(CommandSet::ObjectReference, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok((TypeTag::from_u8(r.read_u8()?)?, r.read_reference_type_id()?))
    }

    /// `ObjectReference.GetValues` (9, 2).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn object_get_values(&self, object_id: u64, field_ids: &[u64]) -> Result<Vec<TaggedValue>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(object_id)?;
        w.write_count(field_ids.len())?;
        for &fid in field_ids {
            w.write_field_id(fid)?;
        }
        let reply = self.send_command(CommandSet::ObjectReference, 2, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        read_tagged_value_list(&mut r)
    }

    /// `ObjectReference.SetValues` (9, 3).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn object_set_values(&self, object_id: u64, values: &[(u64, UntaggedValue)]) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(object_id)?;
        w.write_count(values.len())?;
        for (field_id, value) in values {
            w.write_field_id(*field_id)?;
            w.write_untagged_value(value)?;
        }
        let _ = self.send_command(CommandSet::ObjectReference, 3, w.into_bytes())?;
        Ok(())
    }

    /// `ObjectReference.MonitorInfo` (9, 5).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn object_monitor_info(&self, object_id: u64) -> Result<MonitorInfo> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(object_id)?;
        let reply = self.send_command(CommandSet::ObjectReference, 5, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let owner = r.read_object_id()?;
        let entry_count = r.read_i32()?;
        let count = r.read_count()?;
        let mut waiters = Vec::with_capacity(count);
        for _ in 0..count {
            waiters.push(r.read_object_id()?);
        }
        Ok(MonitorInfo {
            owner,
            entry_count,
            waiters,
        })
    }

    /// `ObjectReference.InvokeMethod` (9, 6).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn object_invoke_method(
        &self,
        object_id: u64,
        thread_id: u64,
        class_id: u64,
        method_id: u64,
        args: &[TaggedValue],
        options: InvokeOptions,
    ) -> Result<InvokeResult> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(object_id)?;
        w.write_object_id(thread_id)?;
        w.write_reference_type_id(class_id)?;
        w.write_method_id(method_id)?;
        w.write_count(args.len())?;
        for arg in args {
            w.write_tagged_value(arg)?;
        }
        w.write_u32(options.bits());
        let reply = self.send_command(CommandSet::ObjectReference, 6, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok(InvokeResult {
            return_value: r.read_tagged_value()?,
            exception: r.read_tagged_object_id()?,
        })
    }

    /// `ObjectReference.DisableCollection` (9, 7).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn object_disable_collection(&self, object_id: u64) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(object_id)?;
        let _ = self.send_command(CommandSet::ObjectReference, 7, w.into_bytes())?;
        Ok(())
    }

    /// `ObjectReference.EnableCollection` (9, 8).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn object_enable_collection(&self, object_id: u64) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(object_id)?;
        let _ = self.send_command(CommandSet::ObjectReference, 8, w.into_bytes())?;
        Ok(())
    }

    /// `ObjectReference.IsCollected` (9, 9).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn object_is_collected(&self, object_id: u64) -> Result<bool> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(object_id)?;
        let reply = self.send_command(CommandSet::ObjectReference, 9, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_bool()
    }

    // -------------------------------------------------------------------------
    // Command Set 10: StringReference
    // -------------------------------------------------------------------------

    /// `StringReference.Value` (10, 1).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn string_value(&self, string_id: u64) -> Result<String> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(string_id)?;
        let reply = self.send_command(CommandSet::StringReference, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_string()
    }

    // -------------------------------------------------------------------------
    // Command Set 11: ThreadReference
    // -------------------------------------------------------------------------

    /// `ThreadReference.Name` (11, 1).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_name(&self, thread_id: u64) -> Result<String> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_string()
    }

    /// `ThreadReference.Suspend` (11, 2).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_suspend(&self, thread_id: u64) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let _ = self.send_command(CommandSet::ThreadReference, 2, w.into_bytes())?;
        Ok(())
    }

    /// `ThreadReference.Resume` (11, 3).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_resume(&self, thread_id: u64) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let _ = self.send_command(CommandSet::ThreadReference, 3, w.into_bytes())?;
        Ok(())
    }

    /// `ThreadReference.Status` (11, 4).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_status(&self, thread_id: u64) -> Result<ThreadStatusInfo> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 4, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok(ThreadStatusInfo {
            thread_status: ThreadStatus::from_i32(r.read_i32()?)?,
            suspend_status: r.read_u32()?,
        })
    }

    /// `ThreadReference.ThreadGroup` (11, 5).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_group(&self, thread_id: u64) -> Result<u64> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 5, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_object_id()
    }

    /// `ThreadReference.Frames` (11, 6). Pass `length = -1` to fetch all remaining frames.
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_frames(
        &self,
        thread_id: u64,
        start_frame: i32,
        length: i32,
    ) -> Result<Vec<FrameInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        w.write_i32(start_frame);
        w.write_i32(length);
        let reply = self.send_command(CommandSet::ThreadReference, 6, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut frames = Vec::with_capacity(count);
        for _ in 0..count {
            frames.push(FrameInfo {
                frame_id: r.read_frame_id()?,
                location: r.read_location()?,
            });
        }
        Ok(frames)
    }

    /// `ThreadReference.FrameCount` (11, 7).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_frame_count(&self, thread_id: u64) -> Result<i32> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 7, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_i32()
    }

    /// `ThreadReference.OwnedMonitors` (11, 8).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_owned_monitors(&self, thread_id: u64) -> Result<Vec<TaggedObjectId>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 8, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(r.read_tagged_object_id()?);
        }
        Ok(out)
    }

    /// `ThreadReference.CurrentContendedMonitor` (11, 9).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_current_contended_monitor(&self, thread_id: u64) -> Result<TaggedObjectId> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 9, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_tagged_object_id()
    }

    /// `ThreadReference.Stop` (11, 10).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_stop(&self, thread_id: u64, throwable_id: u64) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        w.write_object_id(throwable_id)?;
        let _ = self.send_command(CommandSet::ThreadReference, 10, w.into_bytes())?;
        Ok(())
    }

    /// `ThreadReference.Interrupt` (11, 11).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_interrupt(&self, thread_id: u64) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let _ = self.send_command(CommandSet::ThreadReference, 11, w.into_bytes())?;
        Ok(())
    }

    /// `ThreadReference.SuspendCount` (11, 12).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_suspend_count(&self, thread_id: u64) -> Result<i32> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 12, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_i32()
    }

    /// `ThreadReference.OwnedMonitorsStackDepthInfo` (11, 13).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_owned_monitors_stack_depth_info(
        &self,
        thread_id: u64,
    ) -> Result<Vec<MonitorStackDepthInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 13, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(MonitorStackDepthInfo {
                monitor: r.read_tagged_object_id()?,
                stack_depth: r.read_i32()?,
            });
        }
        Ok(out)
    }

    /// `ThreadReference.ForceEarlyReturn` (11, 14).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_force_early_return(&self, thread_id: u64, value: &TaggedValue) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        w.write_tagged_value(value)?;
        let _ = self.send_command(CommandSet::ThreadReference, 14, w.into_bytes())?;
        Ok(())
    }

    /// `ThreadReference.IsVirtual` (11, 15).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_is_virtual(&self, thread_id: u64) -> Result<bool> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        let reply = self.send_command(CommandSet::ThreadReference, 15, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_bool()
    }

    // -------------------------------------------------------------------------
    // Command Set 12: ThreadGroupReference
    // -------------------------------------------------------------------------

    /// `ThreadGroupReference.Name` (12, 1).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_group_name(&self, group_id: u64) -> Result<String> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(group_id)?;
        let reply = self.send_command(CommandSet::ThreadGroupReference, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_string()
    }

    /// `ThreadGroupReference.Parent` (12, 2).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_group_parent(&self, group_id: u64) -> Result<u64> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(group_id)?;
        let reply = self.send_command(CommandSet::ThreadGroupReference, 2, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_object_id()
    }

    /// `ThreadGroupReference.Children` (12, 3).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn thread_group_children(&self, group_id: u64) -> Result<ThreadGroupChildren> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(group_id)?;
        let reply = self.send_command(CommandSet::ThreadGroupReference, 3, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let t_count = r.read_count()?;
        let mut child_threads = Vec::with_capacity(t_count);
        for _ in 0..t_count {
            child_threads.push(r.read_object_id()?);
        }
        let g_count = r.read_count()?;
        let mut child_groups = Vec::with_capacity(g_count);
        for _ in 0..g_count {
            child_groups.push(r.read_object_id()?);
        }
        Ok(ThreadGroupChildren {
            child_threads,
            child_groups,
        })
    }

    // -------------------------------------------------------------------------
    // Command Set 13: ArrayReference
    // -------------------------------------------------------------------------

    /// `ArrayReference.Length` (13, 1).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn array_length(&self, array_id: u64) -> Result<i32> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(array_id)?;
        let reply = self.send_command(CommandSet::ArrayReference, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_i32()
    }

    /// `ArrayReference.GetValues` (13, 2).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn array_get_values(
        &self,
        array_id: u64,
        first_index: i32,
        length: i32,
    ) -> Result<Vec<TaggedValue>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(array_id)?;
        w.write_i32(first_index);
        w.write_i32(length);
        let reply = self.send_command(CommandSet::ArrayReference, 2, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_array_region()
    }

    /// `ArrayReference.SetValues` (13, 3).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn array_set_values(
        &self,
        array_id: u64,
        first_index: i32,
        values: &[UntaggedValue],
    ) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(array_id)?;
        w.write_i32(first_index);
        w.write_count(values.len())?;
        for value in values {
            w.write_untagged_value(value)?;
        }
        let _ = self.send_command(CommandSet::ArrayReference, 3, w.into_bytes())?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Command Set 14: ClassLoaderReference
    // -------------------------------------------------------------------------

    /// `ClassLoaderReference.VisibleClasses` (14, 1).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn class_loader_visible_classes(&self, loader_id: u64) -> Result<Vec<NestedTypeInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(loader_id)?;
        let reply = self.send_command(CommandSet::ClassLoaderReference, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        read_nested_type_list(&mut r)
    }

    // -------------------------------------------------------------------------
    // Command Set 15: EventRequest
    // -------------------------------------------------------------------------

    /// `EventRequest.Set` (15, 1). Returns the assigned `requestID`.
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn event_request_set(
        &self,
        event_kind: EventKind,
        suspend_policy: SuspendPolicy,
        modifiers: &[EventModifier],
    ) -> Result<i32> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_u8(event_kind.as_u8());
        w.write_u8(suspend_policy.as_u8());
        w.write_count(modifiers.len())?;
        for modifier in modifiers {
            w.write_event_modifier(modifier)?;
        }
        let reply = self.send_command(CommandSet::EventRequest, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_i32()
    }

    /// `EventRequest.Clear` (15, 2).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn event_request_clear(&self, event_kind: EventKind, request_id: i32) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_u8(event_kind.as_u8());
        w.write_i32(request_id);
        let _ = self.send_command(CommandSet::EventRequest, 2, w.into_bytes())?;
        Ok(())
    }

    /// `EventRequest.ClearAllBreakpoints` (15, 3).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn event_request_clear_all_breakpoints(&self) -> Result<()> {
        let _ = self.send_command(CommandSet::EventRequest, 3, Vec::new())?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Command Set 16: StackFrame
    // -------------------------------------------------------------------------

    /// `StackFrame.GetValues` (16, 1).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn stack_frame_get_values(
        &self,
        thread_id: u64,
        frame_id: u64,
        slots: &[(i32, Tag)],
    ) -> Result<Vec<TaggedValue>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        w.write_frame_id(frame_id)?;
        w.write_count(slots.len())?;
        for &(slot, sig_byte) in slots {
            w.write_i32(slot);
            w.write_u8(sig_byte.as_u8());
        }
        let reply = self.send_command(CommandSet::StackFrame, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        read_tagged_value_list(&mut r)
    }

    /// `StackFrame.SetValues` (16, 2).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn stack_frame_set_values(
        &self,
        thread_id: u64,
        frame_id: u64,
        slot_values: &[(i32, TaggedValue)],
    ) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        w.write_frame_id(frame_id)?;
        w.write_count(slot_values.len())?;
        for (slot, value) in slot_values {
            w.write_i32(*slot);
            w.write_tagged_value(value)?;
        }
        let _ = self.send_command(CommandSet::StackFrame, 2, w.into_bytes())?;
        Ok(())
    }

    /// `StackFrame.ThisObject` (16, 3).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn stack_frame_this_object(&self, thread_id: u64, frame_id: u64) -> Result<TaggedObjectId> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        w.write_frame_id(frame_id)?;
        let reply = self.send_command(CommandSet::StackFrame, 3, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_tagged_object_id()
    }

    /// `StackFrame.PopFrames` (16, 4).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn stack_frame_pop_frames(&self, thread_id: u64, frame_id: u64) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(thread_id)?;
        w.write_frame_id(frame_id)?;
        let _ = self.send_command(CommandSet::StackFrame, 4, w.into_bytes())?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Command Set 17: ClassObjectReference
    // -------------------------------------------------------------------------

    /// `ClassObjectReference.ReflectedType` (17, 1).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn class_object_reflected_type(&self, class_object_id: u64) -> Result<(TypeTag, u64)> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(class_object_id)?;
        let reply = self.send_command(CommandSet::ClassObjectReference, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok((TypeTag::from_u8(r.read_u8()?)?, r.read_reference_type_id()?))
    }

    // -------------------------------------------------------------------------
    // Command Set 18: ModuleReference
    // -------------------------------------------------------------------------

    /// `ModuleReference.Name` (18, 1).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn module_name(&self, module_id: u64) -> Result<String> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(module_id)?;
        let reply = self.send_command(CommandSet::ModuleReference, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_string()
    }

    /// `ModuleReference.ClassLoader` (18, 2).
    ///
    /// # Errors
    /// Returns [`crate::Error`] on transport, protocol, or JDWP error.
    pub fn module_class_loader(&self, module_id: u64) -> Result<u64> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_object_id(module_id)?;
        let reply = self.send_command(CommandSet::ModuleReference, 2, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_object_id()
    }
}
