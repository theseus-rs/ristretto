use crate::VM;
use ristretto_classloader::{Class, Method};
use std::sync::OnceLock;
use tracing::{debug, info};

#[inline]
pub(super) fn fast_jit_trace_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("RISTRETTO_FAST_JIT_TRACE").is_ok())
}

pub(super) fn is_truthy_env_value(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

#[inline]
pub(super) fn jit_stress_xcomp_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let is_truthy = |key: &str| {
            std::env::var(key)
                .ok()
                .as_deref()
                .is_some_and(is_truthy_env_value)
        };
        is_truthy("RISTRETTO_JIT_STRESS_XCOMP") || is_truthy("CONFORMANCE_JIT_STRESS")
    })
}

pub(super) fn log_fast_jit_symbol(
    tag: &str,
    class: &Class,
    method: &Method,
    addr: usize,
    code_bytes: usize,
) {
    if fast_jit_trace_enabled() {
        #[expect(clippy::print_stderr, reason = "opt-in diagnostic trace")]
        {
            eprintln!(
                "[fast-jit {tag}] {}.{}{}|0x{addr:x}+0x{code_bytes:x}",
                class.name(),
                method.name(),
                method.descriptor()
            );
        }
    }
}

pub(super) fn log_fast_jit_outcome(
    class: &Class,
    method: &Method,
    error: Option<&dyn std::fmt::Display>,
) {
    let trace = fast_jit_trace_enabled();
    match error {
        None => {
            if trace {
                #[expect(clippy::print_stderr, reason = "opt-in diagnostic trace")]
                {
                    eprintln!(
                        "[fast-jit OK] {}.{}{}",
                        class.name(),
                        method.name(),
                        method.descriptor()
                    );
                }
            }
            info!(
                "fast-JIT compiled {}.{}{}",
                class.name(),
                method.name(),
                method.descriptor()
            );
        }
        Some(error) => {
            if trace {
                #[expect(clippy::print_stderr, reason = "opt-in diagnostic trace")]
                {
                    eprintln!(
                        "[fast-jit ERR] {}.{}{}: {error}",
                        class.name(),
                        method.name(),
                        method.descriptor()
                    );
                }
            }
            debug!(
                "fast-JIT skipped {}.{}{}: {error}",
                class.name(),
                method.name(),
                method.descriptor()
            );
        }
    }
}

pub(crate) fn is_jdk_class_name(name: &str) -> bool {
    name.starts_with("java/")
        || name.starts_with("javax/")
        || name.starts_with("jdk/")
        || name.starts_with("sun/")
        || name.starts_with("com/sun/")
        || name.starts_with("org/w3c/")
        || name.starts_with("org/xml/")
        || name.starts_with("org/ietf/")
        || name.starts_with("org/jcp/")
}

/// Returns `true` if `method` is a thread entrypoint, JDK daemon loop, or blocking wait/park
/// wrapper that must remain on the async interpreter so Tokio task cancellation (`VM::drop`,
/// `Shutdown.halt0`, and runtime teardown) is never blocked inside synchronous `block_in_place`
/// calls holding a strong `Arc<VM>`.
pub(super) fn is_daemon_blocking_method(class: &Class, method: &Method) -> bool {
    let cname = class.name();
    let mname = method.name();
    (cname == "java/lang/ref/Reference"
        && matches!(
            mname,
            "processPendingReferences" | "waitForReferenceProcessing" | "tryHandlePending"
        ))
        || cname.starts_with("java/lang/ref/Reference$")
        || (cname == "java/lang/ref/Finalizer" && mname == "runAllFinalizers")
        || cname.starts_with("java/lang/ref/Finalizer$")
        || (cname == "java/lang/ref/ReferenceQueue" && mname == "remove")
        || (cname == "java/lang/ref/NativeReferenceQueue" && mname == "remove")
        || cname.starts_with("java/lang/ref/NativeReferenceQueue$")
        || (cname == "jdk/internal/ref/CleanerImpl" && mname == "run")
        || (cname == "java/lang/Object" && matches!(mname, "wait" | "wait0"))
        || (cname == "java/lang/Thread" && matches!(mname, "run" | "sleep" | "join"))
        || (cname == "java/util/concurrent/locks/LockSupport"
            && matches!(mname, "park" | "parkNanos" | "parkUntil"))
        || (cname == "java/util/concurrent/ForkJoinWorkerThread" && mname == "run")
        || (cname == "java/util/concurrent/ThreadPoolExecutor" && mname == "runWorker")
        || (cname == "java/util/TimerThread" && matches!(mname, "run" | "mainLoop"))
}

/// Returns `true` if `method` is `@CallerSensitive`, `@ScopedMemoryAccess$Scoped`, or part of
/// stack-walking / reflection / `AccessController` machinery whose frames must remain visible on
/// `Thread`'s Java call stack (so it must execute via normal VM dispatch rather than direct
/// fast-JIT calls or inlining).
pub(crate) fn is_stack_sensitive_method(class: &Class, method: &Method) -> bool {
    if method.is_scoped_memory_access() {
        return true;
    }
    let cname = class.name();
    let mname = method.name();
    let is_reflect_stack_sensitive = (cname.starts_with("jdk/internal/reflect/")
        || (cname.starts_with("sun/reflect/") && !cname.starts_with("sun/reflect/generics/")))
        && !(cname == "jdk/internal/reflect/ReflectionFactory"
            && matches!(
                mname,
                "copyMethod"
                    | "copyField"
                    | "copyConstructor"
                    | "leafCopyMethod"
                    | "langReflectAccess"
                    | "getExecutableSharedParameterTypes"
            ))
        && !(cname == "jdk/internal/reflect/Reflection"
            && matches!(mname, "verifyMemberAccess" | "isCallerSensitive"))
        && cname != "jdk/internal/reflect/DirectConstructorHandleAccessor";
    let is_fjp_stack_sensitive = (cname.starts_with("java/util/concurrent/ForkJoinPool")
        || cname.starts_with("java/util/concurrent/ForkJoinWorkerThread"))
        && !((cname == "java/util/concurrent/ForkJoinPool$WorkQueue"
            && matches!(
                mname,
                "push"
                    | "pop"
                    | "nextLocalTask"
                    | "tryUnpush"
                    | "tryRemoveAndExec"
                    | "tryPoll"
                    | "growArray"
                    | "unlockPhase"
                    | "tryLockPhase"
                    | "lockPhase"
                    | "getAndClearSlot"
                    | "setSlotVolatile"
                    | "casSlotToNull"
                    | "getSlot"
            ))
            || (cname == "java/util/concurrent/ForkJoinPool"
                && matches!(mname, "helpJoin" | "slotOffset")));
    let class_file = method
        .class_file()
        .cloned()
        .unwrap_or_else(|| class.current_class_file());
    // On Java 24+ (JEP 486: permanently disable Security Manager), `AccessController.doPrivileged*`
    // are pure-Java wrappers that simply invoke `action.run()` with zero stack-walk semantics.
    let is_access_controller_stack_sensitive = cname == "java/security/AccessController"
        && (class_file.version.java() < ristretto_classfile::JAVA_24.java()
            || !matches!(mname, "doPrivileged" | "doPrivilegedWithCombiner"));
    if is_reflect_stack_sensitive
        || is_access_controller_stack_sensitive
        || cname == "java/lang/SecurityManager"
        || cname.starts_with("java/lang/StackWalker")
        || cname.starts_with("java/lang/StackStreamFactory")
        || cname.starts_with("jdk/internal/vm/Continuation")
        || cname.starts_with("java/lang/VirtualThread")
        || cname.starts_with("java/lang/ScopedValue")
        || cname == "jdk/internal/misc/CarrierThread"
        || cname.starts_with("jdk/internal/misc/CarrierThread$")
        || is_fjp_stack_sensitive
        || (cname == "java/lang/Thread" && mname == "runWith")
    {
        return true;
    }
    let cp = &class_file.constant_pool;
    for attr in &method.definition().attributes {
        let (ristretto_classfile::attributes::Attribute::RuntimeVisibleAnnotations {
            annotations,
            ..
        }
        | ristretto_classfile::attributes::Attribute::RuntimeInvisibleAnnotations {
            annotations,
            ..
        }) = attr
        else {
            continue;
        };
        for ann in annotations {
            if let Ok(ann_type) = cp.try_get_utf8(ann.type_index)
                && (ann_type == "Ljdk/internal/reflect/CallerSensitive;"
                    || ann_type == "Lsun/reflect/CallerSensitive;")
            {
                return true;
            }
        }
    }
    false
}

pub(crate) fn can_redefine_classes(vm: &VM) -> bool {
    vm.is_debug_active()
        || ristretto_types::InstrumentationManager::for_vm(vm).is_ok_and(|manager| {
            manager.agents().iter().any(|agent| {
                let caps = agent.capabilities();
                caps.can_redefine_classes || caps.can_retransform_classes
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_truthy_env_value_parses_boolean_tokens() {
        for truthy in ["1", "true", "TRUE", " True ", "yes", "YES", "on", "On"] {
            assert!(
                is_truthy_env_value(truthy),
                "expected truthy for {truthy:?}"
            );
        }
        for falsy in ["", "0", "false", "no", "off", "random"] {
            assert!(!is_truthy_env_value(falsy), "expected falsy for {falsy:?}");
        }
        let _ = jit_stress_xcomp_enabled();
    }

    #[tokio::test]
    async fn policy_helpers_cover_logging_and_classification() -> crate::Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let obj_cls = thread.class("java/lang/Object").await?;
        let to_str = obj_cls.try_get_method("toString", "()Ljava/lang/String;")?;
        log_fast_jit_symbol("T1", &obj_cls, &to_str, 0x1000, 64);
        log_fast_jit_outcome(&obj_cls, &to_str, None);
        log_fast_jit_outcome(&obj_cls, &to_str, Some(&"unsupported opcode"));
        assert!(is_jdk_class_name("java/lang/Object"));
        assert!(is_jdk_class_name("org/w3c/dom/Node"));
        assert!(!is_jdk_class_name("com/example/App"));
        assert!(!is_daemon_blocking_method(&obj_cls, &to_str));
        assert!(!is_stack_sensitive_method(&obj_cls, &to_str));
        assert!(!can_redefine_classes(&vm));
        Ok(())
    }
}
