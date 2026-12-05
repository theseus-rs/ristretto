//! JDWP client commands for `VirtualMachine` (1), `ReferenceType` (2), `ClassType` (3),
//! `ArrayType` (4), `InterfaceType` (5), and `Method` (6).

use super::JdwpClient;
use super::types::{
    Capabilities, CapabilitiesNew, ClassInfo, ClassMatchInfo, ClassPaths, ConstantPoolInfo,
    FieldInfo, InvokeResult, LineEntry, LineTable, MethodInfo, NestedTypeInfo, NewInstanceResult,
    VariableSlot, VariableTable, VmVersion, read_nested_type_list, read_tagged_value_list,
};
use crate::error::{Error, Result};
use crate::protocol::{
    ClassStatus, CommandSet, IdSizes, InvokeOptions, PacketReader, PacketWriter, TaggedObjectId,
    TaggedValue, TypeTag, UntaggedValue,
};

impl JdwpClient {
    // -------------------------------------------------------------------------
    // Command Set 1: VirtualMachine
    // -------------------------------------------------------------------------

    /// `VirtualMachine.Version` (1, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_version(&self) -> Result<VmVersion> {
        let reply = self.send_command(CommandSet::VirtualMachine, 1, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok(VmVersion {
            description: r.read_string()?,
            jdwp_major: r.read_i32()?,
            jdwp_minor: r.read_i32()?,
            vm_version: r.read_string()?,
            vm_name: r.read_string()?,
        })
    }

    /// `VirtualMachine.ClassesBySignature` (1, 2).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_classes_by_signature(&self, signature: &str) -> Result<Vec<ClassMatchInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_string(signature)?;
        let reply = self.send_command(CommandSet::VirtualMachine, 2, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(ClassMatchInfo {
                ref_type_tag: TypeTag::from_u8(r.read_u8()?)?,
                type_id: r.read_reference_type_id()?,
                status: ClassStatus(r.read_u32()?),
            });
        }
        Ok(out)
    }

    /// `VirtualMachine.AllClasses` (1, 3).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_all_classes(&self) -> Result<Vec<ClassInfo>> {
        let reply = self.send_command(CommandSet::VirtualMachine, 3, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(ClassInfo {
                ref_type_tag: TypeTag::from_u8(r.read_u8()?)?,
                type_id: r.read_reference_type_id()?,
                signature: r.read_string()?,
                generic_signature: String::new(),
                status: ClassStatus(r.read_u32()?),
            });
        }
        Ok(out)
    }

    /// `VirtualMachine.AllThreads` (1, 4).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_all_threads(&self) -> Result<Vec<u64>> {
        let reply = self.send_command(CommandSet::VirtualMachine, 4, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(r.read_object_id()?);
        }
        Ok(out)
    }

    /// `VirtualMachine.TopLevelThreadGroups` (1, 5).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_top_level_thread_groups(&self) -> Result<Vec<u64>> {
        let reply = self.send_command(CommandSet::VirtualMachine, 5, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(r.read_object_id()?);
        }
        Ok(out)
    }

    /// `VirtualMachine.Dispose` (1, 6).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_dispose(&self) -> Result<()> {
        let _ = self.send_command(CommandSet::VirtualMachine, 6, Vec::new())?;
        Ok(())
    }

    /// `VirtualMachine.IDSizes` (1, 7).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_id_sizes(&self) -> Result<IdSizes> {
        let reply = self.send_command(CommandSet::VirtualMachine, 7, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let field = u8::try_from(r.read_i32()?)
            .map_err(|_| Error::Protocol("invalid fieldID size".to_string()))?;
        let method = u8::try_from(r.read_i32()?)
            .map_err(|_| Error::Protocol("invalid methodID size".to_string()))?;
        let object = u8::try_from(r.read_i32()?)
            .map_err(|_| Error::Protocol("invalid objectID size".to_string()))?;
        let ref_type = u8::try_from(r.read_i32()?)
            .map_err(|_| Error::Protocol("invalid referenceTypeID size".to_string()))?;
        let frame = u8::try_from(r.read_i32()?)
            .map_err(|_| Error::Protocol("invalid frameID size".to_string()))?;
        Ok(IdSizes {
            field_id_size: field,
            method_id_size: method,
            object_id_size: object,
            reference_type_id_size: ref_type,
            frame_id_size: frame,
        })
    }

    /// `VirtualMachine.Suspend` (1, 8).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_suspend(&self) -> Result<()> {
        let _ = self.send_command(CommandSet::VirtualMachine, 8, Vec::new())?;
        Ok(())
    }

    /// `VirtualMachine.Resume` (1, 9).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_resume(&self) -> Result<()> {
        let _ = self.send_command(CommandSet::VirtualMachine, 9, Vec::new())?;
        Ok(())
    }

    /// `VirtualMachine.Exit` (1, 10).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_exit(&self, exit_code: i32) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_i32(exit_code);
        let _ = self.send_command(CommandSet::VirtualMachine, 10, w.into_bytes())?;
        Ok(())
    }

    /// `VirtualMachine.CreateString` (1, 11).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_create_string(&self, value: &str) -> Result<u64> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_string(value)?;
        let reply = self.send_command(CommandSet::VirtualMachine, 11, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_object_id()
    }

    /// `VirtualMachine.Capabilities` (1, 12).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_capabilities(&self) -> Result<Capabilities> {
        let reply = self.send_command(CommandSet::VirtualMachine, 12, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        read_capabilities(&mut r)
    }

    /// `VirtualMachine.ClassPaths` (1, 13).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_class_paths(&self) -> Result<ClassPaths> {
        let reply = self.send_command(CommandSet::VirtualMachine, 13, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let base_dir = r.read_string()?;
        let cp_count = r.read_count()?;
        let mut classpaths = Vec::with_capacity(cp_count);
        for _ in 0..cp_count {
            classpaths.push(r.read_string()?);
        }
        let boot_count = r.read_count()?;
        let mut boot_classpaths = Vec::with_capacity(boot_count);
        for _ in 0..boot_count {
            boot_classpaths.push(r.read_string()?);
        }
        Ok(ClassPaths {
            base_dir,
            classpaths,
            boot_classpaths,
        })
    }

    /// `VirtualMachine.DisposeObjects` (1, 14).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_dispose_objects(&self, requests: &[(u64, i32)]) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_count(requests.len())?;
        for &(object_id, ref_cnt) in requests {
            w.write_object_id(object_id)?;
            w.write_i32(ref_cnt);
        }
        let _ = self.send_command(CommandSet::VirtualMachine, 14, w.into_bytes())?;
        Ok(())
    }

    /// `VirtualMachine.HoldEvents` (1, 15).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_hold_events(&self) -> Result<()> {
        let _ = self.send_command(CommandSet::VirtualMachine, 15, Vec::new())?;
        Ok(())
    }

    /// `VirtualMachine.ReleaseEvents` (1, 16).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_release_events(&self) -> Result<()> {
        let _ = self.send_command(CommandSet::VirtualMachine, 16, Vec::new())?;
        Ok(())
    }

    /// `VirtualMachine.CapabilitiesNew` (1, 17).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_capabilities_new(&self) -> Result<CapabilitiesNew> {
        let reply = self.send_command(CommandSet::VirtualMachine, 17, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let base = read_capabilities(&mut r)?;
        Ok(CapabilitiesNew {
            base,
            can_redefine_classes: r.read_bool()?,
            can_add_method: r.read_bool()?,
            can_unrestrictedly_redefine_classes: r.read_bool()?,
            can_pop_frames: r.read_bool()?,
            can_use_instance_filters: r.read_bool()?,
            can_get_source_debug_extension: r.read_bool()?,
            can_request_vm_death_event: r.read_bool()?,
            can_set_default_stratum: r.read_bool()?,
            can_get_instance_info: r.read_bool()?,
            can_request_monitor_events: r.read_bool()?,
            can_get_monitor_frame_info: r.read_bool()?,
            can_use_source_name_filters: r.read_bool()?,
            can_get_constant_pool: r.read_bool()?,
            can_force_early_return: r.read_bool()?,
        })
    }

    /// `VirtualMachine.RedefineClasses` (1, 18).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_redefine_classes(&self, classes: &[(u64, &[u8])]) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_count(classes.len())?;
        for &(ref_type, classfile) in classes {
            w.write_reference_type_id(ref_type)?;
            w.write_count(classfile.len())?;
            w.write_bytes(classfile);
        }
        let _ = self.send_command(CommandSet::VirtualMachine, 18, w.into_bytes())?;
        Ok(())
    }

    /// `VirtualMachine.SetDefaultStratum` (1, 19).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_set_default_stratum(&self, stratum_id: &str) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_string(stratum_id)?;
        let _ = self.send_command(CommandSet::VirtualMachine, 19, w.into_bytes())?;
        Ok(())
    }

    /// `VirtualMachine.AllClassesWithGeneric` (1, 20).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_all_classes_with_generic(&self) -> Result<Vec<ClassInfo>> {
        let reply = self.send_command(CommandSet::VirtualMachine, 20, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(ClassInfo {
                ref_type_tag: TypeTag::from_u8(r.read_u8()?)?,
                type_id: r.read_reference_type_id()?,
                signature: r.read_string()?,
                generic_signature: r.read_string()?,
                status: ClassStatus(r.read_u32()?),
            });
        }
        Ok(out)
    }

    /// `VirtualMachine.AllModules` (1, 22).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn vm_all_modules(&self) -> Result<Vec<u64>> {
        let reply = self.send_command(CommandSet::VirtualMachine, 22, Vec::new())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(r.read_object_id()?);
        }
        Ok(out)
    }

    // -------------------------------------------------------------------------
    // Command Set 2: ReferenceType
    // -------------------------------------------------------------------------

    /// `ReferenceType.Signature` (2, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_signature(&self, ref_type: u64) -> Result<String> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_string()
    }

    /// `ReferenceType.ClassLoader` (2, 2).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_class_loader(&self, ref_type: u64) -> Result<u64> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 2, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_object_id()
    }

    /// `ReferenceType.Modifiers` (2, 3).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_modifiers(&self, ref_type: u64) -> Result<u32> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 3, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_u32()
    }

    /// `ReferenceType.Fields` (2, 4).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_fields(&self, ref_type: u64) -> Result<Vec<FieldInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 4, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(FieldInfo {
                field_id: r.read_field_id()?,
                name: r.read_string()?,
                signature: r.read_string()?,
                generic_signature: String::new(),
                mod_bits: r.read_u32()?,
            });
        }
        Ok(out)
    }

    /// `ReferenceType.Methods` (2, 5).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_methods(&self, ref_type: u64) -> Result<Vec<MethodInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 5, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(MethodInfo {
                method_id: r.read_method_id()?,
                name: r.read_string()?,
                signature: r.read_string()?,
                generic_signature: String::new(),
                mod_bits: r.read_u32()?,
            });
        }
        Ok(out)
    }

    /// `ReferenceType.GetValues` (2, 6) for static fields.
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_get_values(
        &self,
        ref_type: u64,
        field_ids: &[u64],
    ) -> Result<Vec<TaggedValue>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        w.write_count(field_ids.len())?;
        for &fid in field_ids {
            w.write_field_id(fid)?;
        }
        let reply = self.send_command(CommandSet::ReferenceType, 6, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        read_tagged_value_list(&mut r)
    }

    /// `ReferenceType.SourceFile` (2, 7).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_source_file(&self, ref_type: u64) -> Result<String> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 7, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_string()
    }

    /// `ReferenceType.NestedTypes` (2, 8).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_nested_types(&self, ref_type: u64) -> Result<Vec<NestedTypeInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 8, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        read_nested_type_list(&mut r)
    }

    /// `ReferenceType.Status` (2, 9).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_status(&self, ref_type: u64) -> Result<ClassStatus> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 9, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok(ClassStatus(r.read_u32()?))
    }

    /// `ReferenceType.Interfaces` (2, 10).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_interfaces(&self, ref_type: u64) -> Result<Vec<u64>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 10, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(r.read_reference_type_id()?);
        }
        Ok(out)
    }

    /// `ReferenceType.ClassObject` (2, 11).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_class_object(&self, ref_type: u64) -> Result<u64> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 11, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_object_id()
    }

    /// `ReferenceType.SourceDebugExtension` (2, 12).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_source_debug_extension(&self, ref_type: u64) -> Result<String> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 12, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_string()
    }

    /// `ReferenceType.SignatureWithGeneric` (2, 13).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_signature_with_generic(&self, ref_type: u64) -> Result<(String, String)> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 13, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok((r.read_string()?, r.read_string()?))
    }

    /// `ReferenceType.FieldsWithGeneric` (2, 14).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_fields_with_generic(&self, ref_type: u64) -> Result<Vec<FieldInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 14, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(FieldInfo {
                field_id: r.read_field_id()?,
                name: r.read_string()?,
                signature: r.read_string()?,
                generic_signature: r.read_string()?,
                mod_bits: r.read_u32()?,
            });
        }
        Ok(out)
    }

    /// `ReferenceType.MethodsWithGeneric` (2, 15).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_methods_with_generic(&self, ref_type: u64) -> Result<Vec<MethodInfo>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 15, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(MethodInfo {
                method_id: r.read_method_id()?,
                name: r.read_string()?,
                signature: r.read_string()?,
                generic_signature: r.read_string()?,
                mod_bits: r.read_u32()?,
            });
        }
        Ok(out)
    }

    /// `ReferenceType.ClassFileVersion` (2, 17).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_class_file_version(&self, ref_type: u64) -> Result<(i32, i32)> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 17, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok((r.read_i32()?, r.read_i32()?))
    }

    /// `ReferenceType.ConstantPool` (2, 18).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_constant_pool(&self, ref_type: u64) -> Result<ConstantPoolInfo> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 18, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let count = r.read_i32()?;
        let len = r.read_count()?;
        let bytes = r.read_bytes(len)?.to_vec();
        Ok(ConstantPoolInfo { count, bytes })
    }

    /// `ReferenceType.Module` (2, 19).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn ref_type_module(&self, ref_type: u64) -> Result<u64> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        let reply = self.send_command(CommandSet::ReferenceType, 19, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_object_id()
    }

    // -------------------------------------------------------------------------
    // Command Set 3: ClassType
    // -------------------------------------------------------------------------

    /// `ClassType.Superclass` (3, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn class_superclass(&self, class_id: u64) -> Result<u64> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(class_id)?;
        let reply = self.send_command(CommandSet::ClassType, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_reference_type_id()
    }

    /// `ClassType.SetValues` (3, 2) for static fields.
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn class_set_values(&self, class_id: u64, values: &[(u64, UntaggedValue)]) -> Result<()> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(class_id)?;
        w.write_count(values.len())?;
        for (field_id, value) in values {
            w.write_field_id(*field_id)?;
            w.write_untagged_value(value)?;
        }
        let _ = self.send_command(CommandSet::ClassType, 2, w.into_bytes())?;
        Ok(())
    }

    /// `ClassType.InvokeMethod` (3, 3) for static method invocation.
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn class_invoke_method(
        &self,
        class_id: u64,
        thread_id: u64,
        method_id: u64,
        args: &[TaggedValue],
        options: InvokeOptions,
    ) -> Result<InvokeResult> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(class_id)?;
        w.write_object_id(thread_id)?;
        w.write_method_id(method_id)?;
        w.write_count(args.len())?;
        for arg in args {
            w.write_tagged_value(arg)?;
        }
        w.write_u32(options.bits());
        let reply = self.send_command(CommandSet::ClassType, 3, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok(InvokeResult {
            return_value: r.read_tagged_value()?,
            exception: r.read_tagged_object_id()?,
        })
    }

    /// `ClassType.NewInstance` (3, 4).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn class_new_instance(
        &self,
        class_id: u64,
        thread_id: u64,
        method_id: u64,
        args: &[TaggedValue],
        options: InvokeOptions,
    ) -> Result<NewInstanceResult> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(class_id)?;
        w.write_object_id(thread_id)?;
        w.write_method_id(method_id)?;
        w.write_count(args.len())?;
        for arg in args {
            w.write_tagged_value(arg)?;
        }
        w.write_u32(options.bits());
        let reply = self.send_command(CommandSet::ClassType, 4, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok(NewInstanceResult {
            new_object: r.read_tagged_object_id()?,
            exception: r.read_tagged_object_id()?,
        })
    }

    // -------------------------------------------------------------------------
    // Command Set 4: ArrayType
    // -------------------------------------------------------------------------

    /// `ArrayType.NewInstance` (4, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn array_type_new_instance(
        &self,
        array_type_id: u64,
        length: i32,
    ) -> Result<TaggedObjectId> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(array_type_id)?;
        w.write_i32(length);
        let reply = self.send_command(CommandSet::ArrayType, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_tagged_object_id()
    }

    // -------------------------------------------------------------------------
    // Command Set 5: InterfaceType
    // -------------------------------------------------------------------------

    /// `InterfaceType.InvokeMethod` (5, 1) for static interface methods.
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn interface_invoke_method(
        &self,
        interface_id: u64,
        thread_id: u64,
        method_id: u64,
        args: &[TaggedValue],
        options: InvokeOptions,
    ) -> Result<InvokeResult> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(interface_id)?;
        w.write_object_id(thread_id)?;
        w.write_method_id(method_id)?;
        w.write_count(args.len())?;
        for arg in args {
            w.write_tagged_value(arg)?;
        }
        w.write_u32(options.bits());
        let reply = self.send_command(CommandSet::InterfaceType, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        Ok(InvokeResult {
            return_value: r.read_tagged_value()?,
            exception: r.read_tagged_object_id()?,
        })
    }

    // -------------------------------------------------------------------------
    // Command Set 6: Method
    // -------------------------------------------------------------------------

    /// `Method.LineTable` (6, 1).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn method_line_table(&self, ref_type: u64, method_id: u64) -> Result<LineTable> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        w.write_method_id(method_id)?;
        let reply = self.send_command(CommandSet::Method, 1, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let start = r.read_i64()?;
        let end = r.read_i64()?;
        let count = r.read_count()?;
        let mut lines = Vec::with_capacity(count);
        for _ in 0..count {
            lines.push(LineEntry {
                line_code_index: r.read_i64()?,
                line_number: r.read_i32()?,
            });
        }
        Ok(LineTable { start, end, lines })
    }

    /// `Method.VariableTable` (6, 2).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn method_variable_table(&self, ref_type: u64, method_id: u64) -> Result<VariableTable> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        w.write_method_id(method_id)?;
        let reply = self.send_command(CommandSet::Method, 2, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let arg_cnt = r.read_i32()?;
        let count = r.read_count()?;
        let mut slots = Vec::with_capacity(count);
        for _ in 0..count {
            slots.push(VariableSlot {
                code_index: r.read_u64()?,
                name: r.read_string()?,
                signature: r.read_string()?,
                generic_signature: String::new(),
                length: r.read_u32()?,
                slot: r.read_i32()?,
            });
        }
        Ok(VariableTable { arg_cnt, slots })
    }

    /// `Method.Bytecodes` (6, 3).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn method_bytecodes(&self, ref_type: u64, method_id: u64) -> Result<Vec<u8>> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        w.write_method_id(method_id)?;
        let reply = self.send_command(CommandSet::Method, 3, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let len = r.read_count()?;
        Ok(r.read_bytes(len)?.to_vec())
    }

    /// `Method.IsObsolete` (6, 4).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn method_is_obsolete(&self, ref_type: u64, method_id: u64) -> Result<bool> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        w.write_method_id(method_id)?;
        let reply = self.send_command(CommandSet::Method, 4, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        r.read_bool()
    }

    /// `Method.VariableTableWithGeneric` (6, 5).
    ///
    /// # Errors
    /// Returns [`Error`] on transport, protocol, or JDWP error.
    pub fn method_variable_table_with_generic(
        &self,
        ref_type: u64,
        method_id: u64,
    ) -> Result<VariableTable> {
        let mut w = PacketWriter::new(self.id_sizes());
        w.write_reference_type_id(ref_type)?;
        w.write_method_id(method_id)?;
        let reply = self.send_command(CommandSet::Method, 5, w.into_bytes())?;
        let mut r = PacketReader::new(&reply.data, self.id_sizes());
        let arg_cnt = r.read_i32()?;
        let count = r.read_count()?;
        let mut slots = Vec::with_capacity(count);
        for _ in 0..count {
            slots.push(VariableSlot {
                code_index: r.read_u64()?,
                name: r.read_string()?,
                signature: r.read_string()?,
                generic_signature: r.read_string()?,
                length: r.read_u32()?,
                slot: r.read_i32()?,
            });
        }
        Ok(VariableTable { arg_cnt, slots })
    }
}

fn read_capabilities(r: &mut PacketReader<'_>) -> Result<Capabilities> {
    Ok(Capabilities {
        can_watch_field_modification: r.read_bool()?,
        can_watch_field_access: r.read_bool()?,
        can_get_bytecodes: r.read_bool()?,
        can_get_synthetic_attribute: r.read_bool()?,
        can_get_owned_monitor_info: r.read_bool()?,
        can_get_current_contended_monitor: r.read_bool()?,
        can_get_monitor_info: r.read_bool()?,
    })
}
