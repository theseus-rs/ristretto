use super::Thread;
use crate::JavaError::VerifyError;
use crate::configuration::VerifyMode;
use crate::{Result, VM};
use ristretto_classfile::attributes::Instruction;
use ristretto_classfile::verifiers::bytecode::{VerifierConfig, verify_class};
use ristretto_classfile::verifiers::context::{MemberAccess, VerificationContext};
use ristretto_classfile::{FieldAccessFlags, JavaStr, JavaString, MethodAccessFlags};
use ristretto_classloader::{Class, ClassLoaderType};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

pub(super) struct RuntimeVerificationContext<'a> {
    pub(super) class: &'a Arc<Class>,
    pub(super) resolved: &'a HashMap<String, Arc<Class>>,
    pub(super) attempted: &'a HashSet<String>,
    pub(super) missing: RefCell<Vec<JavaString>>,
}

impl RuntimeVerificationContext<'_> {
    fn is_attempted(&self, name: &JavaStr) -> bool {
        if name == self.class.java_name() {
            return true;
        }
        let name_str = name.to_str_lossy();
        self.attempted.contains(name_str.as_ref())
    }

    fn lookup(&self, name: &JavaStr) -> Option<&Arc<Class>> {
        if name == self.class.java_name() {
            return Some(self.class);
        }
        let name_str = name.to_str_lossy();
        if let Some(cls) = self.resolved.get(name_str.as_ref()) {
            return Some(cls);
        }
        if !name.as_bytes().starts_with(b"[") && !self.attempted.contains(name_str.as_ref()) {
            self.missing.borrow_mut().push(name.to_owned());
        }
        None
    }

    fn is_class_subclass(sub: &Arc<Class>, sup: &JavaStr) -> bool {
        if sub.java_name() == sup || sup.as_bytes() == b"java/lang/Object" {
            return true;
        }
        let mut current = sub.parent().ok().flatten();
        while let Some(parent) = current {
            if parent.java_name() == sup {
                return true;
            }
            current = parent.parent().ok().flatten();
        }
        false
    }

    fn has_cross_package_protected_super_member(&self, access: &MemberAccess<'_>) -> bool {
        let name = access.name.to_str_lossy();
        let descriptor = access.descriptor.to_str_lossy();
        let is_field = matches!(
            access.instruction,
            Instruction::Getfield(_) | Instruction::Putfield(_)
        );
        let mut current = self.class.parent().ok().flatten();
        while let Some(cls) = current {
            let is_protected = if is_field {
                cls.declared_field(name.as_ref())
                    .is_ok_and(|field| field.access_flags().contains(FieldAccessFlags::PROTECTED))
            } else {
                cls.method(name.as_ref(), descriptor.as_ref())
                    .is_some_and(|method| {
                        method.access_flags().contains(MethodAccessFlags::PROTECTED)
                    })
            };
            if is_protected && !self.class.same_runtime_package(&cls).unwrap_or(true) {
                return true;
            }
            current = cls.parent().ok().flatten();
        }
        false
    }

    fn find_protected_declarer(&self, access: &MemberAccess<'_>) -> Option<Arc<Class>> {
        let owner_cls = self.lookup(access.owner)?;
        let name = access.name.to_str_lossy();
        let descriptor = access.descriptor.to_str_lossy();
        let is_field = matches!(
            access.instruction,
            Instruction::Getfield(_) | Instruction::Putfield(_)
        );
        let mut current = Some(owner_cls.clone());
        while let Some(cls) = current {
            if is_field {
                if let Ok(field) = cls.declared_field(name.as_ref()) {
                    if field.access_flags().contains(FieldAccessFlags::PROTECTED) {
                        return Some(cls);
                    }
                    return None;
                }
            } else if let Some(method) = cls.method(name.as_ref(), descriptor.as_ref()) {
                if method.access_flags().contains(MethodAccessFlags::PROTECTED) {
                    return Some(cls);
                }
                return None;
            }
            current = cls.parent().ok().flatten();
        }
        None
    }
}

fn descriptor_to_internal_name(desc: &JavaStr) -> Option<JavaString> {
    let bytes = desc.as_bytes();
    if bytes.starts_with(b"L") && bytes.ends_with(b";") && bytes.len() >= 2 {
        let inner = bytes.get(1..bytes.len().saturating_sub(1))?;
        return JavaString::from_mutf8(inner.to_vec()).ok();
    }
    Some(desc.to_owned())
}

impl VerificationContext for RuntimeVerificationContext<'_> {
    fn verify_member_access(
        &self,
        access: &MemberAccess<'_>,
    ) -> ristretto_classfile::verifiers::error::Result<()> {
        // JVMS §4.10.1.8: for a protected instance member declared in a superclass in a
        // different run-time package, the receiver type must be assignable to current_class.
        if !matches!(
            access.instruction,
            Instruction::Getfield(_)
                | Instruction::Putfield(_)
                | Instruction::Invokevirtual(_)
                | Instruction::Invokespecial(_)
        ) {
            return Ok(());
        }
        let Some(receiver_desc) = access.receiver else {
            return Ok(());
        };
        let Some(recv_name) = descriptor_to_internal_name(receiver_desc) else {
            return Ok(());
        };
        if recv_name.as_java_str() == self.class.java_name() {
            return Ok(());
        }
        // JLS §10.7 / JVMS §4.10.1.8: array.clone() is public even when referenced through
        // java/lang/Object.clone()Ljava/lang/Object; (as emitted by kotlinc and older javac).
        if recv_name.as_bytes().starts_with(b"[")
            && access.name.as_bytes() == b"clone"
            && access.descriptor.as_bytes() == b"()Ljava/lang/Object;"
        {
            return Ok(());
        }
        if !self.has_cross_package_protected_super_member(access) {
            return Ok(());
        }
        let Some(declarer) = self.find_protected_declarer(access) else {
            return Ok(());
        };
        if self.class.same_runtime_package(&declarer).unwrap_or(true) {
            return Ok(());
        }
        if !Self::is_class_subclass(self.class, declarer.java_name()) {
            return Ok(());
        }
        if !self.is_subclass(recv_name.as_java_str(), self.class.java_name())? {
            return Err(
                ristretto_classfile::verifiers::error::VerifyError::VerifyError(format!(
                    "Bad access to protected member {}.{} from {}",
                    access.owner, access.name, access.current_class
                )),
            );
        }
        Ok(())
    }

    fn is_subclass(
        &self,
        subclass: &JavaStr,
        superclass: &JavaStr,
    ) -> ristretto_classfile::verifiers::error::Result<bool> {
        if subclass == superclass || superclass.as_bytes() == b"java/lang/Object" {
            return Ok(true);
        }
        if subclass.as_bytes().starts_with(b"[") || superclass.as_bytes().starts_with(b"[") {
            return Ok(false);
        }
        if let Some(sub_cls) = self.lookup(subclass) {
            return Ok(Self::is_class_subclass(sub_cls, superclass));
        }
        // Optimistically continue only while `subclass` has not yet been demand-loaded.
        // Once loading has been attempted and failed, reject rather than silently passing.
        Ok(!self.is_attempted(subclass))
    }

    fn is_assignable(
        &self,
        target: &JavaStr,
        source: &JavaStr,
    ) -> ristretto_classfile::verifiers::error::Result<bool> {
        if target == source || target.as_bytes() == b"java/lang/Object" {
            return Ok(true);
        }
        if source.as_bytes().starts_with(b"[") {
            if matches!(
                target.as_bytes(),
                b"java/lang/Object" | b"java/lang/Cloneable" | b"java/io/Serializable"
            ) {
                return Ok(true);
            }
            if target.as_bytes().starts_with(b"[") {
                return Ok(true);
            }
            return Ok(false);
        }
        if target.as_bytes().starts_with(b"[") {
            return Ok(false);
        }
        // JVMS §4.10.1.2: bytecode verifier treats interface targets as assignable from any reference.
        match self.lookup(target) {
            Some(target_cls) if target_cls.is_interface() => return Ok(true),
            None if !self.is_attempted(target) => {
                // Queue `source` in the same demand-loading round if also unattempted.
                let _ = self.lookup(source);
                return Ok(true);
            }
            None => {
                // `target` was attempted and failed to load; do not optimistically allow assignment.
                return Ok(false);
            }
            Some(_) => {}
        }
        if let Some(source_cls) = self.lookup(source) {
            return Ok(Self::is_class_subclass(source_cls, target));
        }
        Ok(!self.is_attempted(source))
    }

    fn common_superclass(
        &self,
        class1: &JavaStr,
        class2: &JavaStr,
    ) -> ristretto_classfile::verifiers::error::Result<JavaString> {
        if class1 == class2 {
            return Ok(class1.to_owned());
        }
        if class1.as_bytes() == b"java/lang/Object"
            || class2.as_bytes() == b"java/lang/Object"
            || class1.as_bytes().starts_with(b"[")
            || class2.as_bytes().starts_with(b"[")
        {
            return Ok(JavaString::from("java/lang/Object"));
        }
        let c1 = self.lookup(class1);
        let c2 = self.lookup(class2);
        if let (Some(c1), Some(c2)) = (c1, c2) {
            let mut ancestors = HashSet::new();
            let mut cur = Some(c1.clone());
            while let Some(cls) = cur {
                ancestors.insert(cls.name().to_string());
                cur = cls.parent().ok().flatten();
            }
            let mut cur = Some(c2.clone());
            while let Some(cls) = cur {
                if ancestors.contains(cls.name()) {
                    return Ok(cls.java_name().to_owned());
                }
                cur = cls.parent().ok().flatten();
            }
        }
        Ok(JavaString::from("java/lang/Object"))
    }
}

/// Remove an in-progress class verification guard even when verification fails or panics.
struct ClassVerifyingGuard<'a> {
    verifying: &'a Mutex<HashSet<usize>>,
    class_ptr: Option<usize>,
}

impl Drop for ClassVerifyingGuard<'_> {
    fn drop(&mut self) {
        if let Some(ptr) = self.class_ptr.take()
            && let Ok(mut set) = self.verifying.lock()
        {
            set.remove(&ptr);
        }
    }
}

impl Thread {
    fn is_magic_accessor(class: &Arc<Class>) -> bool {
        let mut current = class.parent().ok().flatten();
        while let Some(parent) = current {
            if matches!(
                parent.name(),
                "sun/reflect/MagicAccessorImpl" | "jdk/internal/reflect/MagicAccessorImpl"
            ) {
                return true;
            }
            current = parent.parent().ok().flatten();
        }
        false
    }

    pub(crate) fn should_verify_class(vm: &VM, class: &Arc<Class>) -> bool {
        if class.is_array() || class.is_primitive() {
            return false;
        }
        match vm.configuration().verify_mode() {
            VerifyMode::All => true,
            VerifyMode::Remote => {
                let is_bootstrap =
                    class
                        .class_loader()
                        .ok()
                        .flatten()
                        .is_some_and(|class_loader| {
                            class_loader.loader_type() == Some(ClassLoaderType::Bootstrap)
                        });
                let is_vm_anonymous = class.dynamic_nest_host().is_some() && !class.is_hidden();
                !is_bootstrap && !is_vm_anonymous && !Self::is_magic_accessor(class)
            }
            VerifyMode::None => false,
        }
    }

    pub(super) fn insert_hierarchy(map: &mut HashMap<String, Arc<Class>>, class: &Arc<Class>) {
        let mut stack = vec![class.clone()];
        while let Some(cur) = stack.pop() {
            let name = cur.name().to_string();
            if map.contains_key(&name) {
                continue;
            }
            map.insert(name, cur.clone());
            if let Ok(Some(parent)) = cur.parent() {
                stack.push(parent);
            }
            if let Ok(interfaces) = cur.interfaces() {
                for iface in interfaces {
                    stack.push(iface);
                }
            }
        }
    }

    async fn verify_class_with_demand_loading(
        &self,
        class: &Arc<Class>,
    ) -> std::result::Result<(), String> {
        let mut resolved = HashMap::new();
        Self::insert_hierarchy(&mut resolved, class);
        let mut attempted: HashSet<String> = HashSet::new();
        attempted.insert(class.name().to_string());

        for _ in 0..32 {
            let context = RuntimeVerificationContext {
                class,
                resolved: &resolved,
                attempted: &attempted,
                missing: RefCell::new(Vec::new()),
            };
            let result = verify_class(class.class_file(), &context, &VerifierConfig::default())
                .map(|_| ())
                .map_err(|error| error.to_string());
            let missing = context.missing.into_inner();
            if missing.is_empty() {
                return result;
            }
            let mut loaded_any = false;
            let mut attempted_new = false;
            for name in missing {
                let name_str = name.to_str_lossy().into_owned();
                if !attempted.insert(name_str.clone()) || resolved.contains_key(&name_str) {
                    continue;
                }
                attempted_new = true;
                if let Ok(loaded) = self.load_referenced_class(class, name.as_java_str()).await {
                    Self::insert_hierarchy(&mut resolved, &loaded);
                    loaded_any = true;
                }
            }
            if !loaded_any && !attempted_new {
                return result;
            }
        }

        let context = RuntimeVerificationContext {
            class,
            resolved: &resolved,
            attempted: &attempted,
            missing: RefCell::new(Vec::new()),
        };
        verify_class(class.class_file(), &context, &VerifierConfig::default())
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    pub(crate) async fn verify_class_if_needed(
        &self,
        vm: &Arc<VM>,
        class: &Arc<Class>,
    ) -> Result<()> {
        if !Self::should_verify_class(vm, class) {
            return Ok(());
        }
        if class.is_verified() {
            if let Err(error) = class.verify_cached_with(|| Ok(())) {
                let class_name = class.name();
                return Err(VerifyError(format!(
                    "Verification failed for class {class_name}: {error}"
                ))
                .into());
            }
            return Ok(());
        }
        let class_ptr = Arc::as_ptr(class) as usize;
        {
            let Ok(mut set) = self.verifying_classes.lock() else {
                return Ok(());
            };
            if !set.is_empty() {
                return Ok(());
            }
            set.insert(class_ptr);
        }
        let _verifying_guard = ClassVerifyingGuard {
            verifying: &self.verifying_classes,
            class_ptr: Some(class_ptr),
        };
        let verify_start = ristretto_types::metrics::monotonic_now();
        let verification_result = self.verify_class_with_demand_loading(class).await;
        if let Some(start) = verify_start {
            let elapsed_ns = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
            ristretto_types::VM::metrics(&**vm).record_class_verified(elapsed_ns);
        }
        if let Err(error) = class.verify_cached_with(|| verification_result) {
            let class_name = class.name();
            return Err(VerifyError(format!(
                "Verification failed for class {class_name}: {error}"
            ))
            .into());
        }
        Ok(())
    }
}
