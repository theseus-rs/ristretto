//! Load-time preparation helpers for Java Flight Recorder (`jdk.jfr.Event`) subclasses.
//!
//! `HotSpot` performs two-stage bytecode instrumentation on `jdk.jfr.Event` and
//! `jdk.internal.event.Event` subclasses:
//!
//! 1. At class load time, `ACC_FINAL` is stripped from `jdk/jfr/Event` lifecycle methods, and
//!    concrete event subclasses receive the synthetic handler/configuration static field,
//!    `startTime`/`duration` instance fields, and empty stub methods (`begin`, `end`, `commit`,
//!    `isEnabled`, `shouldCommit`) so subsequent `JVM.retransformClasses` calls can rewrite
//!    method bodies in place without altering the class schema.
//! 2. At registration / recording time, `JVM.retransformClasses` invokes
//!    `jdk.jfr.internal.JVMUpcalls.onRetransform` to replace those stub bodies with real
//!    `EventWriter` serialization bytecode.

use crate::{Class, Result};
use ristretto_classfile::attributes::{AnnotationElement, Attribute, Instruction};
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, Field, FieldAccessFlags, FieldType, JAVA_8, JAVA_17, Method,
    MethodAccessFlags,
};
use std::sync::Arc;

/// Internal name of the public JFR `Event` base class.
pub const JDK_JFR_EVENT: &str = "jdk/jfr/Event";

/// Internal name of the internal `java.base` JFR `Event` base class (Java 11+).
pub const JDK_INTERNAL_EVENT: &str = "jdk/internal/event/Event";

/// Lifecycle methods on `jdk/jfr/Event` whose `ACC_FINAL` modifier is stripped at load time.
const EVENT_UNFINAL_METHODS: &[(&str, &str)] = &[
    ("begin", "()V"),
    ("end", "()V"),
    ("commit", "()V"),
    ("isEnabled", "()Z"),
    ("shouldCommit", "()Z"),
    ("set", "(ILjava/lang/Object;)V"),
];

/// Instance methods that user subclasses of `jdk/jfr/Event` must not override; overriding any of
/// them marks the event class as excluded from JFR instrumentation.
const EVENT_STUB_METHODS: &[(&str, &str, bool)] = &[
    ("begin", "()V", false),
    ("end", "()V", false),
    ("commit", "()V", false),
    ("isEnabled", "()Z", true),
    ("shouldCommit", "()Z", true),
];

/// Result of load-time JFR preparation on a `ClassFile`.
#[derive(Debug, Default)]
pub struct JfrPreparation {
    /// Whether this class is `jdk/jfr/Event`, `jdk/internal/event/Event`, or any subclass thereof.
    pub is_event_hierarchy: bool,
    /// Whether this class is a concrete (non-abstract, non-interface) event subclass.
    pub is_event_class: bool,
    /// Whether a non-JDK event subclass explicitly overrode one of the reserved `Event` methods.
    pub is_excluded: bool,
    /// Serialized classfile bytes after Stage 1 synthetic member injection, preserved as the
    /// retransform base for `JVM.retransformClasses`.
    pub retransform_base_bytes: Option<Arc<[u8]>>,
}

/// Returns `true` if `name` is one of the two JFR `Event` root base classes.
#[must_use]
pub fn is_jfr_event_base(name: &str) -> bool {
    matches!(name, JDK_JFR_EVENT | JDK_INTERNAL_EVENT)
}

/// Fast-path check for well-known non-JFR superclasses that can never descend from `Event`.
#[must_use]
pub fn is_definitely_not_jfr_event_superclass(super_name: &str) -> bool {
    matches!(
        super_name,
        "java/lang/Object"
            | "java/lang/Enum"
            | "java/lang/Record"
            | "java/lang/Throwable"
            | "java/lang/Exception"
            | "java/lang/RuntimeException"
            | "java/lang/Error"
            | "java/lang/Number"
    )
}

/// Strips `ACC_FINAL` from `jdk/jfr/Event`'s lifecycle methods so subclasses can declare
/// synthetic overrides without failing hierarchy validation.
pub fn strip_event_base_final_flags(class_file: &mut ClassFile<'static>) {
    let cp = &class_file.constant_pool;
    for method in &mut class_file.methods {
        let Ok(name) = cp.try_get_utf8(method.name_index) else {
            continue;
        };
        let Ok(desc) = cp.try_get_utf8(method.descriptor_index) else {
            continue;
        };
        let name_str = name.to_str_lossy();
        let desc_str = desc.to_str_lossy();
        if EVENT_UNFINAL_METHODS
            .iter()
            .any(|(m_name, m_desc)| *m_name == name_str && *m_desc == desc_str)
        {
            method.access_flags.remove(MethodAccessFlags::FINAL);
        }
    }
}

/// Performs Stage 1 load-time JFR preparation on `class_file` before constructing [`Class`].
///
/// `java_major_version` is the VM's class file major version (e.g., `52` for Java 8, `55` for
/// Java 11, `61` for Java 17, `65` for Java 21, `69` for Java 25). When `0`, falls back to
/// `class_file.version.major()`.
///
/// # Errors
///
/// Returns an error if constant pool updates or class file serialization fail.
pub fn prepare_jfr_class_file(
    class_file: &mut ClassFile<'static>,
    java_major_version: u16,
    is_event_subclass: bool,
) -> Result<JfrPreparation> {
    let class_name = class_file.class_name()?.to_str_lossy().into_owned();
    if class_name == JDK_JFR_EVENT {
        strip_event_base_final_flags(class_file);
        return Ok(JfrPreparation {
            is_event_hierarchy: true,
            ..Default::default()
        });
    }
    if class_name == JDK_INTERNAL_EVENT {
        return Ok(JfrPreparation {
            is_event_hierarchy: true,
            ..Default::default()
        });
    }
    if !is_event_subclass {
        return Ok(JfrPreparation::default());
    }

    let non_concrete = ClassAccessFlags::INTERFACE
        | ClassAccessFlags::ABSTRACT
        | ClassAccessFlags::ANNOTATION
        | ClassAccessFlags::ENUM;
    if class_file.access_flags.intersects(non_concrete) {
        return Ok(JfrPreparation {
            is_event_hierarchy: true,
            ..Default::default()
        });
    }

    // Check if a user subclass explicitly declared any reserved instance lifecycle method.
    let is_jdk_event =
        class_name.starts_with("jdk/jfr/") || class_name.starts_with("jdk/internal/");
    if !is_jdk_event && has_user_overridden_event_method(class_file) {
        return Ok(JfrPreparation {
            is_event_hierarchy: true,
            is_event_class: true,
            is_excluded: true,
            retransform_base_bytes: None,
        });
    }

    let effective_major = if java_major_version != 0 {
        java_major_version
    } else {
        class_file.version.major()
    };

    // Inject the synthetic static handler / configuration field expected by EventInstrumentation.
    let (static_field_name, static_field_desc) = if effective_major <= JAVA_8.major() {
        ("eventHandler", "Ljdk/jfr/proxy/internal/EventHandlerProxy;")
    } else if effective_major <= JAVA_17.major() {
        ("eventHandler", "Ljava/lang/Object;")
    } else {
        ("eventConfiguration", "Ljava/lang/Object;")
    };
    add_field_if_missing(
        class_file,
        static_field_name,
        static_field_desc,
        FieldAccessFlags::PRIVATE | FieldAccessFlags::STATIC | FieldAccessFlags::SYNTHETIC,
    )?;

    // Inject synthetic transient startTime / duration fields if not already declared.
    let instance_flags =
        FieldAccessFlags::PRIVATE | FieldAccessFlags::TRANSIENT | FieldAccessFlags::SYNTHETIC;
    add_field_if_missing(class_file, "startTime", "J", instance_flags)?;
    add_field_if_missing(class_file, "duration", "J", instance_flags)?;

    // Inject synthetic stub lifecycle methods if not already declared.
    for &(method_name, method_desc, returns_false) in EVENT_STUB_METHODS {
        add_stub_method_if_missing(class_file, method_name, method_desc, returns_false)?;
    }

    let mut prepared_bytes = Vec::new();
    class_file.to_bytes(&mut prepared_bytes)?;

    Ok(JfrPreparation {
        is_event_hierarchy: true,
        is_event_class: true,
        is_excluded: false,
        retransform_base_bytes: Some(Arc::from(prepared_bytes)),
    })
}

/// Returns `true` if `class` is a concrete subclass of `jdk/jfr/Event` whose effective
/// `@jdk.jfr.Registered` annotation (walking up the superclass chain) is `true` (the default).
///
/// Returns `false` for classes extending only `jdk/internal/event/Event`, excluded event classes,
/// or classes annotated (directly or via an ancestor such as `jdk.jfr.events.AbstractJDKEvent`)
/// with `@jdk.jfr.Registered(false)`.
#[must_use]
pub fn should_auto_register_event_class(class: &Arc<Class>) -> bool {
    if !class.is_jfr_event_class() || class.is_jfr_excluded() {
        return false;
    }

    // Walk up the superclass chain: confirm it descends from jdk/jfr/Event (not only
    // jdk/internal/event/Event) and find the closest @jdk.jfr.Registered annotation.
    let mut extends_public_event = false;
    let mut registered: Option<bool> = None;
    let mut current = Some(Arc::clone(class));
    while let Some(cls) = current {
        if cls.name() == JDK_JFR_EVENT {
            extends_public_event = true;
            break;
        }
        if cls.name() == JDK_INTERNAL_EVENT {
            break;
        }
        if registered.is_none() {
            registered = class_registered_annotation(&cls);
        }
        current = cls.parent().ok().flatten();
    }

    extends_public_event && registered.unwrap_or(true)
}

fn class_registered_annotation(class: &Class) -> Option<bool> {
    let cf = class.class_file();
    let cp = &cf.constant_pool;
    for attr in &cf.attributes {
        let Attribute::RuntimeVisibleAnnotations { annotations, .. } = attr else {
            continue;
        };
        for annotation in annotations {
            let Ok(type_name) = cp.try_get_utf8(annotation.type_index) else {
                continue;
            };
            if type_name.as_bytes() != b"Ljdk/jfr/Registered;" {
                continue;
            }
            for pair in &annotation.elements {
                if let Ok(elem_name) = cp.try_get_utf8(pair.name_index)
                    && elem_name.as_bytes() == b"value"
                    && let AnnotationElement::Boolean { const_value_index } = pair.value
                    && let Ok(val) = cp.try_get_integer(const_value_index)
                {
                    return Some(*val != 0);
                }
            }
            // @Registered with no explicit value defaults to true.
            return Some(true);
        }
    }
    None
}

fn has_user_overridden_event_method(class_file: &ClassFile<'static>) -> bool {
    let cp = &class_file.constant_pool;
    for method in &class_file.methods {
        if method
            .access_flags
            .intersects(MethodAccessFlags::STATIC | MethodAccessFlags::SYNTHETIC)
        {
            continue;
        }
        let Ok(name) = cp.try_get_utf8(method.name_index) else {
            continue;
        };
        let Ok(desc) = cp.try_get_utf8(method.descriptor_index) else {
            continue;
        };
        let name_str = name.to_str_lossy();
        let desc_str = desc.to_str_lossy();
        if EVENT_STUB_METHODS
            .iter()
            .any(|(m_name, m_desc, _)| *m_name == name_str && *m_desc == desc_str)
        {
            return true;
        }
    }
    false
}

fn add_field_if_missing(
    class_file: &mut ClassFile<'static>,
    field_name: &str,
    field_desc: &str,
    access_flags: FieldAccessFlags,
) -> Result<()> {
    let exists = class_file.fields.iter().any(|field| {
        class_file
            .constant_pool
            .try_get_utf8(field.name_index)
            .is_ok_and(|n| n.as_bytes() == field_name.as_bytes())
    });
    if exists {
        return Ok(());
    }
    let name_index = class_file.constant_pool.add_utf8(field_name)?;
    let descriptor_index = class_file.constant_pool.add_utf8(field_desc)?;
    let field_type = FieldType::parse(field_desc)?;
    class_file.fields.push(Field {
        access_flags,
        name_index,
        descriptor_index,
        field_type,
        attributes: Vec::new(),
    });
    Ok(())
}

fn add_stub_method_if_missing(
    class_file: &mut ClassFile<'static>,
    method_name: &str,
    method_desc: &str,
    returns_false: bool,
) -> Result<()> {
    let exists = class_file.methods.iter().any(|method| {
        !method.access_flags.contains(MethodAccessFlags::STATIC)
            && class_file
                .constant_pool
                .try_get_utf8(method.name_index)
                .is_ok_and(|n| n.as_bytes() == method_name.as_bytes())
            && class_file
                .constant_pool
                .try_get_utf8(method.descriptor_index)
                .is_ok_and(|d| d.as_bytes() == method_desc.as_bytes())
    });
    if exists {
        return Ok(());
    }
    let name_index = class_file.constant_pool.add_utf8(method_name)?;
    let descriptor_index = class_file.constant_pool.add_utf8(method_desc)?;
    let code_name_index = class_file.constant_pool.add_utf8("Code")?;
    let (max_stack, code) = if returns_false {
        (1, vec![Instruction::Iconst_0, Instruction::Ireturn])
    } else {
        (0, vec![Instruction::Return])
    };
    let code_attr = Attribute::Code {
        name_index: code_name_index,
        max_stack,
        max_locals: 1,
        code,
        exception_table: Vec::new(),
        attributes: Vec::new(),
    };
    class_file.methods.push(Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNTHETIC,
        name_index,
        descriptor_index,
        attributes: vec![code_attr],
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::attributes::{Annotation, AnnotationValuePair};
    use ristretto_classfile::{ConstantPool, JAVA_21};

    fn make_class_file(name: &str) -> Result<ClassFile<'static>> {
        let mut cp = ConstantPool::new();
        let this_class = cp.add_class(name)?;
        Ok(ClassFile {
            version: JAVA_21,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class,
            ..Default::default()
        })
    }

    #[test]
    fn test_jfr_preparation_edge_cases_and_invalid_cp_entries() -> Result<()> {
        // Non-event class returns default immediately.
        let mut plain = make_class_file("com/example/Plain")?;
        let prep = prepare_jfr_class_file(&mut plain, 65, false)?;
        assert!(!prep.is_event_hierarchy);
        assert!(!prep.is_event_class);
        assert!(!prep.is_excluded);
        assert!(prep.retransform_base_bytes.is_none());

        // strip_event_base_final_flags skips invalid name/descriptor CP entries cleanly.
        let mut base = make_class_file(JDK_JFR_EVENT)?;
        let valid_name = base.constant_pool.add_utf8("begin")?;
        let valid_desc = base.constant_pool.add_utf8("()V")?;
        base.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::FINAL,
            name_index: 999,
            descriptor_index: valid_desc,
            attributes: Vec::new(),
        });
        base.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::FINAL,
            name_index: valid_name,
            descriptor_index: 999,
            attributes: Vec::new(),
        });
        base.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::FINAL,
            name_index: valid_name,
            descriptor_index: valid_desc,
            attributes: Vec::new(),
        });
        let base_prep = prepare_jfr_class_file(&mut base, 0, false)?;
        assert!(base_prep.is_event_hierarchy);
        assert!(
            !base.methods[2]
                .access_flags
                .contains(MethodAccessFlags::FINAL)
        );

        // User subclass overriding commit()V is marked excluded; invalid CP indices skipped first.
        let mut user_overridden = make_class_file("com/example/CustomEvent")?;
        let commit_name = user_overridden.constant_pool.add_utf8("commit")?;
        let commit_desc = user_overridden.constant_pool.add_utf8("()V")?;
        user_overridden.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: 999,
            descriptor_index: commit_desc,
            attributes: Vec::new(),
        });
        user_overridden.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: commit_name,
            descriptor_index: 999,
            attributes: Vec::new(),
        });
        user_overridden.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: commit_name,
            descriptor_index: commit_desc,
            attributes: Vec::new(),
        });
        let excluded_prep = prepare_jfr_class_file(&mut user_overridden, 0, true)?;
        assert!(excluded_prep.is_event_hierarchy);
        assert!(excluded_prep.is_event_class);
        assert!(excluded_prep.is_excluded);
        assert!(excluded_prep.retransform_base_bytes.is_none());

        // Calling prepare_jfr_class_file with java_major_version=0 and existing fields/stub methods
        // reuses them without duplicating.
        let mut jdk_ev = make_class_file("jdk/jfr/events/SampleEvent")?;
        let first = prepare_jfr_class_file(&mut jdk_ev, 0, true)?;
        assert!(first.is_event_class);
        assert!(first.retransform_base_bytes.is_some());
        let field_count = jdk_ev.fields.len();
        let method_count = jdk_ev.methods.len();
        let second = prepare_jfr_class_file(&mut jdk_ev, 0, true)?;
        assert!(second.is_event_class);
        assert_eq!(jdk_ev.fields.len(), field_count);
        assert_eq!(jdk_ev.methods.len(), method_count);
        Ok(())
    }

    #[expect(clippy::too_many_lines)]
    #[test]
    fn test_should_auto_register_event_class_annotations() -> Result<()> {
        let base_cf = make_class_file(JDK_JFR_EVENT)?;
        let base_cls = Class::from(None, base_cf)?;

        let make_annotated = |name: &str, reg_value: Option<Option<i32>>| -> Result<Arc<Class>> {
            let mut cf = make_class_file(name)?;
            if let Some(opt_val) = reg_value {
                let rva_name = cf.constant_pool.add_utf8("RuntimeVisibleAnnotations")?;
                let reg_type = cf.constant_pool.add_utf8("Ljdk/jfr/Registered;")?;
                let elements = if let Some(v) = opt_val {
                    let val_name = cf.constant_pool.add_utf8("value")?;
                    let val_idx = cf.constant_pool.add_integer(v)?;
                    vec![AnnotationValuePair {
                        name_index: val_name,
                        value: AnnotationElement::Boolean {
                            const_value_index: val_idx,
                        },
                    }]
                } else {
                    Vec::new()
                };
                cf.attributes.push(Attribute::RuntimeVisibleAnnotations {
                    name_index: rva_name,
                    annotations: vec![
                        Annotation {
                            type_index: 999,
                            elements: Vec::new(),
                        },
                        Annotation {
                            type_index: reg_type,
                            elements,
                        },
                    ],
                });
            }
            let cls = Class::from(None, cf)?;
            cls.set_parent(Some(Arc::clone(&base_cls)))?;
            cls.apply_jfr_preparation(&JfrPreparation {
                is_event_hierarchy: true,
                is_event_class: true,
                is_excluded: false,
                retransform_base_bytes: None,
            });
            Ok(cls)
        };

        let reg_false = make_annotated("com/example/RegFalse", Some(Some(0)))?;
        assert!(!should_auto_register_event_class(&reg_false));

        let reg_true = make_annotated("com/example/RegTrue", Some(Some(1)))?;
        assert!(should_auto_register_event_class(&reg_true));

        let reg_default = make_annotated("com/example/RegDefault", Some(None))?;
        assert!(should_auto_register_event_class(&reg_default));

        let reg_none = make_annotated("com/example/RegNone", None)?;
        assert!(should_auto_register_event_class(&reg_none));

        // Inheriting from jdk/internal/event/Event does not auto-register.
        let internal_base = Class::from(None, make_class_file(JDK_INTERNAL_EVENT)?)?;
        let internal_sub = Class::from(None, make_class_file("jdk/internal/event/MyEv")?)?;
        internal_sub.set_parent(Some(internal_base))?;
        internal_sub.apply_jfr_preparation(&JfrPreparation {
            is_event_hierarchy: true,
            is_event_class: true,
            is_excluded: false,
            retransform_base_bytes: None,
        });
        assert!(!should_auto_register_event_class(&internal_sub));

        // Exercise prepare_jfr_class_file across JDK_JFR_EVENT, JDK_INTERNAL_EVENT, non-subclass,
        // abstract/interface, user-overridden lifecycle method, Java 8/11/25, and major == 0 fallback.
        let mut base_jfr = make_class_file(JDK_JFR_EVENT)?;
        let begin_n = base_jfr.constant_pool.add_utf8("begin")?;
        let void_d = base_jfr.constant_pool.add_utf8("()V")?;
        base_jfr.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::FINAL,
            name_index: begin_n,
            descriptor_index: void_d,
            attributes: Vec::new(),
        });
        base_jfr.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: 999,
            descriptor_index: 999,
            attributes: Vec::new(),
        });
        let p_base = prepare_jfr_class_file(&mut base_jfr, 69, false)?;
        assert!(p_base.is_event_hierarchy);
        assert!(
            !base_jfr.methods[0]
                .access_flags
                .contains(MethodAccessFlags::FINAL)
        );

        let mut int_ev = make_class_file(JDK_INTERNAL_EVENT)?;
        assert!(prepare_jfr_class_file(&mut int_ev, 69, false)?.is_event_hierarchy);

        let mut plain = make_class_file("com/example/Plain")?;
        assert!(!prepare_jfr_class_file(&mut plain, 69, false)?.is_event_hierarchy);

        let mut abs_ev = make_class_file("com/example/AbsEvent")?;
        abs_ev.access_flags = ClassAccessFlags::PUBLIC | ClassAccessFlags::ABSTRACT;
        let p_abs = prepare_jfr_class_file(&mut abs_ev, 69, true)?;
        assert!(p_abs.is_event_hierarchy && !p_abs.is_event_class);

        let mut user_override = make_class_file("com/example/UserEvent")?;
        let commit_n = user_override.constant_pool.add_utf8("commit")?;
        let commit_d = user_override.constant_pool.add_utf8("()V")?;
        user_override.methods.push(Method {
            access_flags: MethodAccessFlags::STATIC,
            name_index: commit_n,
            descriptor_index: commit_d,
            attributes: Vec::new(),
        });
        user_override.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: 999,
            descriptor_index: 999,
            attributes: Vec::new(),
        });
        user_override.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: commit_n,
            descriptor_index: commit_d,
            attributes: Vec::new(),
        });
        let p_excl = prepare_jfr_class_file(&mut user_override, 69, true)?;
        assert!(p_excl.is_excluded);

        for major in [0u16, JAVA_8.major(), JAVA_17.major(), 69u16] {
            let mut ev = make_class_file("com/example/ConcreteEvent")?;
            let prep = prepare_jfr_class_file(&mut ev, major, true)?;
            assert!(
                prep.is_event_class && !prep.is_excluded && prep.retransform_base_bytes.is_some()
            );
        }
        Ok(())
    }
}
