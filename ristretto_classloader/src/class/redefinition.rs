//! Instrumentation class redefinition, retransformation, and JFR metadata.

use super::{Class, MethodEntry, MethodSet};
use crate::{Method, Result};
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{ClassAccessFlags, ClassFile, JavaStr, MethodAccessFlags};
use std::cmp::Ordering as CmpOrdering;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Swappable payload installed when a class is redefined or retransformed via
/// `java.lang.instrument.Instrumentation`.
#[derive(Debug)]
pub(super) struct RedefinedClassPayload {
    version: u64,
    class_file: Arc<ClassFile<'static>>,
    pub(super) methods: MethodSet,
    source_file: Option<String>,
}

impl Class {
    /// Get the latest `Arc<ClassFile>` for this class, reflecting any `Instrumentation`
    /// redefinition.
    #[must_use]
    pub fn current_class_file(&self) -> Arc<ClassFile<'static>> {
        if self.redefinition_version.load(Ordering::Acquire) == 0 {
            return Arc::clone(&self.class_file);
        }
        self.redefined_payload.read().as_ref().map_or_else(
            || Arc::clone(&self.class_file),
            |p| Arc::clone(&p.class_file),
        )
    }

    /// Get the latest source file name for this class, reflecting any redefinition.
    #[must_use]
    pub fn current_source_file(&self) -> Option<String> {
        if self.redefinition_version.load(Ordering::Acquire) == 0 {
            return self.source_file.clone();
        }
        self.redefined_payload
            .read()
            .as_ref()
            .map_or_else(|| self.source_file.clone(), |p| p.source_file.clone())
    }

    /// Get the monotonic redefinition version (`0` if never redefined).
    #[must_use]
    pub fn redefinition_version(&self) -> u64 {
        self.redefinition_version.load(Ordering::Acquire)
    }

    /// Get the base class file bytes retained for `Instrumentation.retransformClasses`.
    #[must_use]
    pub fn retransform_base_bytes(&self) -> Option<Arc<[u8]>> {
        self.retransform_base_bytes.read().clone()
    }

    /// Set the base class file bytes retained for `Instrumentation.retransformClasses`.
    pub fn set_retransform_base_bytes(&self, bytes: Option<Arc<[u8]>>) {
        *self.retransform_base_bytes.write() = bytes;
    }

    /// Apply load-time JFR preparation metadata to this class.
    pub fn apply_jfr_preparation(&self, prep: &crate::jfr::JfrPreparation) {
        if prep.is_event_hierarchy {
            self.jfr_event_hierarchy.store(true, Ordering::Release);
        }
        if prep.is_event_class {
            self.jfr_event_class.store(true, Ordering::Release);
        }
        if prep.is_excluded {
            self.jfr_excluded.store(true, Ordering::Release);
        }
        if let Some(base_bytes) = &prep.retransform_base_bytes {
            self.set_retransform_base_bytes(Some(Arc::clone(base_bytes)));
        }
    }

    /// Returns `true` if this class is `jdk/jfr/Event`, `jdk/internal/event/Event`, or a subclass.
    #[must_use]
    pub fn is_jfr_event_hierarchy(&self) -> bool {
        self.jfr_event_hierarchy.load(Ordering::Acquire)
    }

    /// Returns `true` if this class is a concrete JFR event subclass.
    #[must_use]
    pub fn is_jfr_event_class(&self) -> bool {
        self.jfr_event_class.load(Ordering::Acquire)
    }

    /// Returns `true` if this JFR event subclass is excluded from instrumentation.
    #[must_use]
    pub fn is_jfr_excluded(&self) -> bool {
        self.jfr_excluded.load(Ordering::Acquire)
    }

    /// Returns `true` if `JVM.retransformClasses` has instrumented this class.
    #[must_use]
    pub fn is_jfr_instrumented(&self) -> bool {
        self.jfr_instrumented.load(Ordering::Acquire)
    }

    /// Marks whether this class has been instrumented by JFR.
    pub fn set_jfr_instrumented(&self, instrumented: bool) {
        self.jfr_instrumented.store(instrumented, Ordering::Release);
    }

    /// Validate that `new_class_file` preserves schema compatibility with this class for
    /// `Instrumentation.redefineClasses` / `retransformClasses`.
    ///
    /// # Errors
    /// Returns an error describing the incompatible schema change if the class name, modifiers,
    /// hierarchy, fields, or method signatures changed.
    #[expect(
        clippy::too_many_lines,
        reason = "JVMS/JVMTI redefinition schema validation checks class, hierarchy, fields, and methods in one pass"
    )]
    pub fn validate_redefinition(
        &self,
        new_class_file: &ClassFile<'static>,
    ) -> std::result::Result<(), String> {
        let current = self.current_class_file();
        let old_name = current.class_name().map_err(|e| e.to_string())?;
        let new_name = new_class_file.class_name().map_err(|e| e.to_string())?;
        if old_name != new_name {
            return Err(format!("class name changed from {old_name} to {new_name}"));
        }
        let schema_class_flags = ClassAccessFlags::PUBLIC
            | ClassAccessFlags::FINAL
            | ClassAccessFlags::INTERFACE
            | ClassAccessFlags::ABSTRACT
            | ClassAccessFlags::ANNOTATION
            | ClassAccessFlags::ENUM;
        if (current.access_flags & schema_class_flags)
            != (new_class_file.access_flags & schema_class_flags)
        {
            return Err(format!("class modifiers changed for {old_name}"));
        }
        let old_super = if current.super_class == 0 {
            None
        } else {
            Some(
                current
                    .constant_pool
                    .try_get_class(current.super_class)
                    .map_err(|e| e.to_string())?,
            )
        };
        let new_super = if new_class_file.super_class == 0 {
            None
        } else {
            Some(
                new_class_file
                    .constant_pool
                    .try_get_class(new_class_file.super_class)
                    .map_err(|e| e.to_string())?,
            )
        };
        if old_super != new_super {
            return Err(format!("superclass changed for {old_name}"));
        }
        let old_ifaces: std::result::Result<Vec<_>, _> = current
            .interfaces
            .iter()
            .map(|&idx| current.constant_pool.try_get_class(idx))
            .collect();
        let new_ifaces: std::result::Result<Vec<_>, _> = new_class_file
            .interfaces
            .iter()
            .map(|&idx| new_class_file.constant_pool.try_get_class(idx))
            .collect();
        if old_ifaces.map_err(|e| e.to_string())? != new_ifaces.map_err(|e| e.to_string())? {
            return Err(format!("interfaces changed for {old_name}"));
        }
        if current.fields.len() != new_class_file.fields.len() {
            return Err(format!("field count changed for {old_name}"));
        }
        for (old_field, new_field) in current.fields.iter().zip(new_class_file.fields.iter()) {
            let old_field_name = current
                .constant_pool
                .try_get_utf8(old_field.name_index)
                .map_err(|e| e.to_string())?;
            let new_field_name = new_class_file
                .constant_pool
                .try_get_utf8(new_field.name_index)
                .map_err(|e| e.to_string())?;
            let old_field_desc = current
                .constant_pool
                .try_get_utf8(old_field.descriptor_index)
                .map_err(|e| e.to_string())?;
            let new_field_desc = new_class_file
                .constant_pool
                .try_get_utf8(new_field.descriptor_index)
                .map_err(|e| e.to_string())?;
            if old_field_name != new_field_name
                || old_field_desc != new_field_desc
                || old_field.access_flags != new_field.access_flags
            {
                return Err(format!(
                    "field schema changed for {old_name}.{old_field_name}:{old_field_desc}"
                ));
            }
        }
        match new_class_file.methods.len().cmp(&current.methods.len()) {
            CmpOrdering::Greater => return Err(format!("method added to {old_name}")),
            CmpOrdering::Less => return Err(format!("method deleted from {old_name}")),
            CmpOrdering::Equal => {}
        }
        let mut old_sigs: Vec<(String, String, MethodAccessFlags)> =
            Vec::with_capacity(current.methods.len());
        for old_m in &current.methods {
            let name = current
                .constant_pool
                .try_get_utf8(old_m.name_index)
                .map_err(|e| e.to_string())?
                .to_rust_string();
            let desc = current
                .constant_pool
                .try_get_utf8(old_m.descriptor_index)
                .map_err(|e| e.to_string())?
                .to_rust_string();
            old_sigs.push((name, desc, old_m.access_flags));
        }
        let mut new_sigs: Vec<(String, String, MethodAccessFlags)> =
            Vec::with_capacity(new_class_file.methods.len());
        for new_m in &new_class_file.methods {
            let name = new_class_file
                .constant_pool
                .try_get_utf8(new_m.name_index)
                .map_err(|e| e.to_string())?
                .to_rust_string();
            let desc = new_class_file
                .constant_pool
                .try_get_utf8(new_m.descriptor_index)
                .map_err(|e| e.to_string())?
                .to_rust_string();
            new_sigs.push((name, desc, new_m.access_flags));
        }
        old_sigs.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        new_sigs.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        for ((on, od, of), (nn, nd, nf)) in old_sigs.iter().zip(new_sigs.iter()) {
            if on != nn || od != nd {
                return Err(format!("method deleted from {old_name}: {on}{od}"));
            }
            // HotSpot permits toggling ACC_NATIVE during redefinition.
            if (*of ^ *nf).intersects(!MethodAccessFlags::NATIVE) {
                return Err(format!("method modifiers changed for {old_name}.{on}{od}"));
            }
        }

        // JVMTI / Instrumentation.redefineClasses prohibits adding, removing, or modifying
        // NestHost, NestMembers, PermittedSubclasses, and Record attributes.
        let extract_nest_host =
            |cf: &ClassFile<'static>| -> std::result::Result<Option<String>, String> {
                for attr in &cf.attributes {
                    if let Attribute::NestHost {
                        host_class_index, ..
                    } = attr
                    {
                        let name = cf
                            .constant_pool
                            .try_get_class(*host_class_index)
                            .map_err(|e| e.to_string())?
                            .to_rust_string();
                        return Ok(Some(name));
                    }
                }
                Ok(None)
            };
        if extract_nest_host(&current)? != extract_nest_host(new_class_file)? {
            return Err(format!("NestHost attribute changed for {old_name}"));
        }

        let extract_nest_members =
            |cf: &ClassFile<'static>| -> std::result::Result<Option<BTreeSet<String>>, String> {
                for attr in &cf.attributes {
                    if let Attribute::NestMembers { class_indexes, .. } = attr {
                        let mut members = BTreeSet::new();
                        for &idx in class_indexes {
                            let name = cf
                                .constant_pool
                                .try_get_class(idx)
                                .map_err(|e| e.to_string())?
                                .to_rust_string();
                            members.insert(name);
                        }
                        return Ok(Some(members));
                    }
                }
                Ok(None)
            };
        if extract_nest_members(&current)? != extract_nest_members(new_class_file)? {
            return Err(format!("NestMembers attribute changed for {old_name}"));
        }

        let extract_permitted_subclasses =
            |cf: &ClassFile<'static>| -> std::result::Result<Option<BTreeSet<String>>, String> {
                for attr in &cf.attributes {
                    if let Attribute::PermittedSubclasses { class_indexes, .. } = attr {
                        let mut subclasses = BTreeSet::new();
                        for &idx in class_indexes {
                            let name = cf
                                .constant_pool
                                .try_get_class(idx)
                                .map_err(|e| e.to_string())?
                                .to_rust_string();
                            subclasses.insert(name);
                        }
                        return Ok(Some(subclasses));
                    }
                }
                Ok(None)
            };
        if extract_permitted_subclasses(&current)? != extract_permitted_subclasses(new_class_file)?
        {
            return Err(format!(
                "PermittedSubclasses attribute changed for {old_name}"
            ));
        }

        let extract_record_components = |cf: &ClassFile<'static>| -> std::result::Result<
            Option<Vec<(String, String)>>,
            String,
        > {
            for attr in &cf.attributes {
                if let Attribute::Record { records, .. } = attr {
                    let mut components = Vec::with_capacity(records.len());
                    for record in records {
                        let name = cf
                            .constant_pool
                            .try_get_utf8(record.name_index)
                            .map_err(|e| e.to_string())?
                            .to_rust_string();
                        let desc = cf
                            .constant_pool
                            .try_get_utf8(record.descriptor_index)
                            .map_err(|e| e.to_string())?
                            .to_rust_string();
                        components.push((name, desc));
                    }
                    return Ok(Some(components));
                }
            }
            Ok(None)
        };
        if extract_record_components(&current)? != extract_record_components(new_class_file)? {
            return Err(format!("Record attribute changed for {old_name}"));
        }

        Ok(())
    }

    /// Atomically install a validated replacement `ClassFile` payload on this `Class`, preserving
    /// `Arc<Class>` identity, static storage, instance layout, and active EMCP frames.
    ///
    /// # Errors
    /// Returns an error if method metadata cannot be built from `new_class_file`.
    pub fn apply_redefinition(
        &self,
        mut new_class_file: ClassFile<'static>,
        new_retransform_base_bytes: Option<Arc<[u8]>>,
    ) -> Result<u64> {
        if new_class_file.code_source_url.is_none() {
            new_class_file
                .code_source_url
                .clone_from(&self.class_file.code_source_url);
        }
        let source_file = new_class_file.attributes.iter().find_map(|attribute| {
            if let Attribute::SourceFile {
                source_file_index, ..
            } = attribute
            {
                new_class_file
                    .constant_pool
                    .try_get_utf8(*source_file_index)
                    .ok()
                    .map(JavaStr::to_rust_string)
            } else {
                None
            }
        });
        let class_file = Arc::new(new_class_file);
        let is_scoped_memory_access_class = self.name_str == "jdk/internal/misc/ScopedMemoryAccess";
        let mut methods = MethodSet::with_capacity_and_hasher(
            class_file.methods.len(),
            super::method_set_hasher(),
        );
        for index in 0..class_file.methods.len() {
            let method = Arc::new(Method::from_shared(
                &class_file,
                index,
                is_scoped_memory_access_class,
            )?);
            methods.replace(MethodEntry(method));
        }
        let mut payload_guard = self.redefined_payload.write();
        let next_version = self.redefinition_version.load(Ordering::Acquire) + 1;
        *payload_guard = Some(Arc::new(RedefinedClassPayload {
            version: next_version,
            class_file,
            methods,
            source_file,
        }));
        self.redefinition_version
            .store(next_version, Ordering::Release);
        drop(payload_guard);
        if let Some(base_bytes) = new_retransform_base_bytes {
            *self.retransform_base_bytes.write() = Some(base_bytes);
        }
        Ok(next_version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::{
        ConstantPool, Field, FieldAccessFlags, FieldType, Method as ClassFileMethod,
        MethodAccessFlags,
    };

    fn make_cf(
        name: &str,
        super_name: Option<&str>,
        ifaces: &[&str],
        flags: ClassAccessFlags,
        field_spec: Option<(&str, &str)>,
        methods_spec: &[(&str, &str)],
    ) -> Result<ClassFile<'static>> {
        let mut cp = ConstantPool::new();
        let this_class = cp.add_class(name)?;
        let super_class = if let Some(s) = super_name {
            cp.add_class(s)?
        } else {
            0
        };
        let mut interfaces = Vec::new();
        for &iface in ifaces {
            interfaces.push(cp.add_class(iface)?);
        }
        let mut fields = Vec::new();
        if let Some((fname, fdesc)) = field_spec {
            fields.push(Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: cp.add_utf8(fname)?,
                descriptor_index: cp.add_utf8(fdesc)?,
                field_type: FieldType::parse(fdesc)?,
                attributes: Vec::new(),
            });
        }
        let mut methods = Vec::new();
        for &(mname, mdesc) in methods_spec {
            methods.push(ClassFileMethod {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: cp.add_utf8(mname)?,
                descriptor_index: cp.add_utf8(mdesc)?,
                attributes: Vec::new(),
            });
        }
        Ok(ClassFile {
            access_flags: flags,
            constant_pool: cp,
            this_class,
            super_class,
            interfaces,
            fields,
            methods,
            ..Default::default()
        })
    }

    #[expect(clippy::too_many_lines)]
    #[test]
    fn test_validate_redefinition_rejects_all_incompatible_schema_changes() -> Result<()> {
        let base_cf = make_cf(
            "RedefBase",
            Some("java/lang/Object"),
            &["java/io/Serializable"],
            ClassAccessFlags::PUBLIC,
            Some(("f", "I")),
            &[("foo", "()V")],
        )?;
        let cls = Class::from(None, base_cf.clone())?;
        // current_class_file before any redefinition returns base Arc clone.
        assert_eq!(cls.current_class_file().class_name()?, "RedefBase");

        // 1. Class name changed.
        let diff_name = make_cf(
            "OtherName",
            Some("java/lang/Object"),
            &["java/io/Serializable"],
            ClassAccessFlags::PUBLIC,
            Some(("f", "I")),
            &[("foo", "()V")],
        )?;
        assert!(cls.validate_redefinition(&diff_name).is_err());

        // 2. Class modifiers changed.
        let diff_mods = make_cf(
            "RedefBase",
            Some("java/lang/Object"),
            &["java/io/Serializable"],
            ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL,
            Some(("f", "I")),
            &[("foo", "()V")],
        )?;
        assert!(cls.validate_redefinition(&diff_mods).is_err());

        // 3. Superclass changed.
        let diff_super = make_cf(
            "RedefBase",
            Some("java/lang/Number"),
            &["java/io/Serializable"],
            ClassAccessFlags::PUBLIC,
            Some(("f", "I")),
            &[("foo", "()V")],
        )?;
        assert!(cls.validate_redefinition(&diff_super).is_err());

        // 4. Interfaces changed.
        let diff_ifaces = make_cf(
            "RedefBase",
            Some("java/lang/Object"),
            &["java/lang/Cloneable"],
            ClassAccessFlags::PUBLIC,
            Some(("f", "I")),
            &[("foo", "()V")],
        )?;
        assert!(cls.validate_redefinition(&diff_ifaces).is_err());

        // 5. Field schema changed (descriptor).
        let diff_field = make_cf(
            "RedefBase",
            Some("java/lang/Object"),
            &["java/io/Serializable"],
            ClassAccessFlags::PUBLIC,
            Some(("f", "J")),
            &[("foo", "()V")],
        )?;
        assert!(cls.validate_redefinition(&diff_field).is_err());

        // 6. Method deleted / renamed.
        let diff_method = make_cf(
            "RedefBase",
            Some("java/lang/Object"),
            &["java/io/Serializable"],
            ClassAccessFlags::PUBLIC,
            Some(("f", "I")),
            &[("bar", "()V")],
        )?;
        assert!(cls.validate_redefinition(&diff_method).is_err());

        // 7. Invalid constant-pool index error paths across class, superclass, interfaces, fields,
        //    methods, and NestHost / NestMembers / PermittedSubclasses / Record attributes.
        let mut bad_name = base_cf.clone();
        bad_name.this_class = 999;
        assert!(cls.validate_redefinition(&bad_name).is_err());

        let mut bad_super = base_cf.clone();
        bad_super.super_class = 999;
        assert!(cls.validate_redefinition(&bad_super).is_err());

        let mut bad_iface = base_cf.clone();
        bad_iface.interfaces = vec![999];
        assert!(cls.validate_redefinition(&bad_iface).is_err());

        let mut bad_field_name = base_cf.clone();
        bad_field_name.fields[0].name_index = 999;
        assert!(cls.validate_redefinition(&bad_field_name).is_err());

        let mut bad_field_desc = base_cf.clone();
        bad_field_desc.fields[0].descriptor_index = 999;
        assert!(cls.validate_redefinition(&bad_field_desc).is_err());

        let mut bad_method_name = base_cf.clone();
        bad_method_name.methods[0].name_index = 999;
        assert!(cls.validate_redefinition(&bad_method_name).is_err());

        let mut bad_method_desc = base_cf.clone();
        bad_method_desc.methods[0].descriptor_index = 999;
        assert!(cls.validate_redefinition(&bad_method_desc).is_err());

        let mut bad_nh = base_cf.clone();
        bad_nh.attributes.push(Attribute::NestHost {
            name_index: 1,
            host_class_index: 999,
        });
        assert!(cls.validate_redefinition(&bad_nh).is_err());

        let mut bad_members = base_cf.clone();
        bad_members.attributes.push(Attribute::NestMembers {
            name_index: 1,
            class_indexes: vec![999],
        });
        assert!(cls.validate_redefinition(&bad_members).is_err());

        let mut bad_ps = base_cf.clone();
        bad_ps.attributes.push(Attribute::PermittedSubclasses {
            name_index: 1,
            class_indexes: vec![999],
        });
        assert!(cls.validate_redefinition(&bad_ps).is_err());

        let mut bad_rec_n = base_cf.clone();
        bad_rec_n.attributes.push(Attribute::Record {
            name_index: 1,
            records: vec![ristretto_classfile::attributes::Record {
                name_index: 999,
                descriptor_index: 1,
                attributes: Vec::new(),
            }],
        });
        assert!(cls.validate_redefinition(&bad_rec_n).is_err());

        let mut bad_rec_d = base_cf.clone();
        let ok_n = bad_rec_d.constant_pool.add_utf8("x")?;
        bad_rec_d.attributes.push(Attribute::Record {
            name_index: 1,
            records: vec![ristretto_classfile::attributes::Record {
                name_index: ok_n,
                descriptor_index: 999,
                attributes: Vec::new(),
            }],
        });
        assert!(cls.validate_redefinition(&bad_rec_d).is_err());

        // Method count added/deleted & modifier mismatch.
        let added_method = make_cf(
            "RedefBase",
            Some("java/lang/Object"),
            &["java/io/Serializable"],
            ClassAccessFlags::PUBLIC,
            Some(("f", "I")),
            &[("foo", "()V"), ("extra", "()V")],
        )?;
        assert!(cls.validate_redefinition(&added_method).is_err());
        let deleted_method = make_cf(
            "RedefBase",
            Some("java/lang/Object"),
            &["java/io/Serializable"],
            ClassAccessFlags::PUBLIC,
            Some(("f", "I")),
            &[],
        )?;
        assert!(cls.validate_redefinition(&deleted_method).is_err());
        let mut changed_method_mod = base_cf;
        changed_method_mod.methods[0].access_flags = MethodAccessFlags::PRIVATE;
        assert!(cls.validate_redefinition(&changed_method_mod).is_err());

        Ok(())
    }
}
