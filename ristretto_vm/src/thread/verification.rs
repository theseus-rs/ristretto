use super::Thread;
use crate::JavaError::{
    ClassFormatError, IllegalAccessError, IncompatibleClassChangeError, NoClassDefFoundError,
    UnsupportedClassVersionError, VerifyError,
};
use crate::configuration::VerifyMode;
use crate::{Result, VM};
use ristretto_classfile::attributes::Instruction;
use ristretto_classfile::verifiers::bytecode::{ErrorClass, VerifierConfig, verify_class};
use ristretto_classfile::verifiers::context::{MemberAccess, VerificationContext};
use ristretto_classfile::{ClassFile, FieldAccessFlags, JavaStr, JavaString, MethodAccessFlags};
use ristretto_classloader::{Class, ClassLoaderType, VerificationFailure};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

struct RuntimeVerificationContext<'a> {
    class: &'a Arc<Class>,
    resolved: &'a HashMap<String, Arc<Class>>,
    attempted: &'a HashSet<String>,
    failed: &'a HashMap<String, VerificationFailure>,
    missing: RefCell<Vec<JavaString>>,
}

impl RuntimeVerificationContext<'_> {
    fn failed_load_error(&self, name: &JavaStr) -> ristretto_classfile::verifiers::VerifyError {
        use ristretto_classfile::verifiers::VerifyError as ClassfileVerifyError;
        let name_str = name.to_str_lossy();
        if let Some(failure) = self.failed.get(name_str.as_ref()) {
            match failure.error_class {
                ErrorClass::ClassFormatError => {
                    ClassfileVerifyError::ClassFormatError(failure.message.clone())
                }
                ErrorClass::UnsupportedClassVersionError => {
                    ClassfileVerifyError::UnsupportedClassVersionError(failure.message.clone())
                }
                ErrorClass::NoClassDefFoundError => {
                    ClassfileVerifyError::NoClassDefFoundError(failure.message.clone())
                }
                ErrorClass::IllegalAccessError => {
                    ClassfileVerifyError::IllegalAccessError(failure.message.clone())
                }
                ErrorClass::IncompatibleClassChangeError => {
                    ClassfileVerifyError::IncompatibleClassChangeError(failure.message.clone())
                }
                ErrorClass::VerifyError => {
                    ClassfileVerifyError::VerifyError(failure.message.clone())
                }
            }
        } else {
            ClassfileVerifyError::NoClassDefFoundError(name_str.into_owned())
        }
    }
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
            if self.is_attempted(access.owner)
                && !self
                    .resolved
                    .contains_key(access.owner.to_str_lossy().as_ref())
                && access.owner != self.class.java_name()
                && !access.owner.as_bytes().starts_with(b"[")
            {
                return Err(self.failed_load_error(access.owner));
            }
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
        // Once loading has been attempted and failed, propagate NoClassDefFoundError per JVMS §4.10.1.2.
        if self.is_attempted(subclass) {
            return Err(self.failed_load_error(subclass));
        }
        Ok(true)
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
        // JVMS §4.10.1.2: bytecode verifier treats interface targets as assignable from any reference
        // without loading `source`. Load `target` first to determine whether it is an interface.
        match self.lookup(target) {
            Some(target_cls) if target_cls.is_interface() => return Ok(true),
            None if !self.is_attempted(target) => {
                return Ok(true);
            }
            None => {
                // `target` was attempted and failed to load; propagate NoClassDefFoundError.
                return Err(self.failed_load_error(target));
            }
            Some(_) => {}
        }
        if let Some(source_cls) = self.lookup(source) {
            return Ok(Self::is_class_subclass(source_cls, target));
        }
        if self.is_attempted(source) {
            return Err(self.failed_load_error(source));
        }
        Ok(true)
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
        if c1.is_none() && self.is_attempted(class1) {
            return Err(self.failed_load_error(class1));
        }
        if c2.is_none() && self.is_attempted(class2) {
            return Err(self.failed_load_error(class2));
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
    #[inline]
    fn is_magic_accessor(class: &Arc<Class>) -> bool {
        class.is_magic_accessor()
    }

    pub(crate) fn should_verify_class(vm: &VM, class: &Arc<Class>) -> bool {
        Self::should_verify_class_with_mode(vm.configuration().verify_mode(), class)
    }

    pub(crate) fn should_verify_class_with_mode(
        verify_mode: VerifyMode,
        class: &Arc<Class>,
    ) -> bool {
        if class.is_array() || class.is_primitive() {
            return false;
        }
        match verify_mode {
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

    fn map_demand_load_error(name: &JavaStr, error: &crate::Error) -> VerificationFailure {
        let name_str = name.to_str_lossy().into_owned();
        match error {
            crate::Error::ClassLoaderError(ristretto_classloader::Error::ClassNotFound(_))
            | crate::Error::JavaError(crate::JavaError::ClassNotFoundException(_)) => {
                VerificationFailure::new(ErrorClass::NoClassDefFoundError, name_str)
            }
            crate::Error::JavaError(NoClassDefFoundError(message)) => {
                VerificationFailure::new(ErrorClass::NoClassDefFoundError, message.clone())
            }
            crate::Error::JavaError(ClassFormatError(message)) => {
                VerificationFailure::new(ErrorClass::ClassFormatError, message.clone())
            }
            crate::Error::JavaError(UnsupportedClassVersionError(message)) => {
                VerificationFailure::new(ErrorClass::UnsupportedClassVersionError, message.clone())
            }
            crate::Error::JavaError(IllegalAccessError(message)) => {
                VerificationFailure::new(ErrorClass::IllegalAccessError, message.clone())
            }
            crate::Error::JavaError(IncompatibleClassChangeError(message)) => {
                VerificationFailure::new(ErrorClass::IncompatibleClassChangeError, message.clone())
            }
            crate::Error::JavaError(VerifyError(message)) => {
                VerificationFailure::new(ErrorClass::VerifyError, message.clone())
            }
            crate::Error::UnsupportedClassFileVersion(_)
            | crate::Error::ClassLoaderError(ristretto_classloader::Error::ClassFileError(
                ristretto_classfile::Error::InvalidVersion { .. },
            )) => VerificationFailure::new(
                ErrorClass::UnsupportedClassVersionError,
                error.to_string(),
            ),
            crate::Error::ClassLoaderError(ristretto_classloader::Error::ClassFileError(_)) => {
                VerificationFailure::new(ErrorClass::ClassFormatError, error.to_string())
            }
            crate::Error::Throwable(value) => {
                let throwable_name = value
                    .as_object_ref()
                    .ok()
                    .map(|obj| obj.class().name().to_owned());
                let detail = value
                    .as_object_ref()
                    .ok()
                    .and_then(|obj| obj.value("detailMessage").ok())
                    .and_then(|msg| msg.as_string().ok())
                    .unwrap_or_else(|| name_str.clone());
                match throwable_name.as_deref() {
                    Some("java/lang/ClassFormatError") => {
                        VerificationFailure::new(ErrorClass::ClassFormatError, detail)
                    }
                    Some("java/lang/UnsupportedClassVersionError") => {
                        VerificationFailure::new(ErrorClass::UnsupportedClassVersionError, detail)
                    }
                    Some("java/lang/IllegalAccessError") => {
                        VerificationFailure::new(ErrorClass::IllegalAccessError, detail)
                    }
                    Some("java/lang/IncompatibleClassChangeError") => {
                        VerificationFailure::new(ErrorClass::IncompatibleClassChangeError, detail)
                    }
                    Some("java/lang/VerifyError") => {
                        VerificationFailure::new(ErrorClass::VerifyError, detail)
                    }
                    Some("java/lang/NoClassDefFoundError") => {
                        VerificationFailure::new(ErrorClass::NoClassDefFoundError, detail)
                    }
                    _ => VerificationFailure::new(ErrorClass::NoClassDefFoundError, name_str),
                }
            }
            _ => VerificationFailure::new(ErrorClass::NoClassDefFoundError, name_str),
        }
    }

    pub(super) fn verification_failure_to_error(
        class_name: &str,
        failure: &VerificationFailure,
    ) -> crate::Error {
        match failure.error_class {
            ErrorClass::ClassFormatError => ClassFormatError(format!(
                "Verification failed for class {class_name}: {}",
                failure.message
            ))
            .into(),
            ErrorClass::UnsupportedClassVersionError => UnsupportedClassVersionError(format!(
                "Verification failed for class {class_name}: {}",
                failure.message
            ))
            .into(),
            ErrorClass::NoClassDefFoundError => {
                NoClassDefFoundError(failure.message.clone()).into()
            }
            ErrorClass::IllegalAccessError => IllegalAccessError(format!(
                "Verification failed for class {class_name}: {}",
                failure.message
            ))
            .into(),
            ErrorClass::IncompatibleClassChangeError => IncompatibleClassChangeError(format!(
                "Verification failed for class {class_name}: {}",
                failure.message
            ))
            .into(),
            ErrorClass::VerifyError => VerifyError(format!(
                "Verification failed for class {class_name}: {}",
                failure.message
            ))
            .into(),
        }
    }

    pub(super) async fn verify_class_file_with_demand_loading(
        &self,
        class: &Arc<Class>,
        class_file: &ClassFile<'_>,
    ) -> std::result::Result<(), VerificationFailure> {
        let mut resolved = HashMap::new();
        Self::insert_hierarchy(&mut resolved, class);
        let mut attempted: HashSet<String> = HashSet::new();
        attempted.insert(class.name().to_string());
        let mut failed: HashMap<String, VerificationFailure> = HashMap::new();
        let config = VerifierConfig::default().with_deferred_reflection_attributes(true);

        for _ in 0..32 {
            let context = RuntimeVerificationContext {
                class,
                resolved: &resolved,
                attempted: &attempted,
                failed: &failed,
                missing: RefCell::new(Vec::new()),
            };
            let result = verify_class(class_file, &context, &config)
                .map(|_| ())
                .map_err(|error| VerificationFailure::from_verify_error(&error));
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
                match self.load_referenced_class(class, name.as_java_str()).await {
                    Ok(loaded) => {
                        Self::insert_hierarchy(&mut resolved, &loaded);
                        loaded_any = true;
                    }
                    Err(error) => {
                        failed.insert(name_str, Self::map_demand_load_error(&name, &error));
                    }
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
            failed: &failed,
            missing: RefCell::new(Vec::new()),
        };
        verify_class(class_file, &context, &config)
            .map(|_| ())
            .map_err(|error| VerificationFailure::from_verify_error(&error))
    }

    async fn verify_class_with_demand_loading(
        &self,
        class: &Arc<Class>,
    ) -> std::result::Result<(), VerificationFailure> {
        self.verify_class_file_with_demand_loading(class, class.class_file())
            .await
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
            if let Err(failure) = class.verify_cached_with(|| Ok(())) {
                return Err(Self::verification_failure_to_error(class.name(), failure));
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
        if let Err(failure) = class.verify_cached_with(|| verification_result) {
            return Err(Self::verification_failure_to_error(class.name(), failure));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::verifiers::VerifyError as ClassfileVerifyError;
    use ristretto_classfile::{ConstantPool, JAVA_21};

    fn dummy_class(name: &str) -> Result<Arc<Class>> {
        let mut constant_pool = ConstantPool::new();
        let this_class = constant_pool.add_class(name)?;
        Ok(Class::from(
            None,
            ClassFile {
                version: JAVA_21,
                constant_pool,
                this_class,
                ..Default::default()
            },
        )?)
    }

    #[test]
    fn test_failed_load_error_maps_all_error_classes_and_fallback() -> Result<()> {
        let cls = dummy_class("pkg/Owner")?;
        let resolved = HashMap::new();
        let attempted = HashSet::new();
        let mut failed = HashMap::new();
        failed.insert(
            "a/Fmt".to_string(),
            VerificationFailure::new(ErrorClass::ClassFormatError, "fmt".to_string()),
        );
        failed.insert(
            "a/Ver".to_string(),
            VerificationFailure::new(ErrorClass::UnsupportedClassVersionError, "ver".to_string()),
        );
        failed.insert(
            "a/Ncdf".to_string(),
            VerificationFailure::new(ErrorClass::NoClassDefFoundError, "ncdf".to_string()),
        );
        failed.insert(
            "a/Iae".to_string(),
            VerificationFailure::new(ErrorClass::IllegalAccessError, "iae".to_string()),
        );
        failed.insert(
            "a/Icce".to_string(),
            VerificationFailure::new(ErrorClass::IncompatibleClassChangeError, "icce".to_string()),
        );
        failed.insert(
            "a/Ve".to_string(),
            VerificationFailure::new(ErrorClass::VerifyError, "ve".to_string()),
        );
        let ctx = RuntimeVerificationContext {
            class: &cls,
            resolved: &resolved,
            attempted: &attempted,
            failed: &failed,
            missing: RefCell::new(Vec::new()),
        };

        assert!(matches!(
            ctx.failed_load_error(JavaStr::try_from_str("a/Fmt")?),
            ClassfileVerifyError::ClassFormatError(_)
        ));
        assert!(matches!(
            ctx.failed_load_error(JavaStr::try_from_str("a/Ver")?),
            ClassfileVerifyError::UnsupportedClassVersionError(_)
        ));
        assert!(matches!(
            ctx.failed_load_error(JavaStr::try_from_str("a/Ncdf")?),
            ClassfileVerifyError::NoClassDefFoundError(_)
        ));
        assert!(matches!(
            ctx.failed_load_error(JavaStr::try_from_str("a/Iae")?),
            ClassfileVerifyError::IllegalAccessError(_)
        ));
        assert!(matches!(
            ctx.failed_load_error(JavaStr::try_from_str("a/Icce")?),
            ClassfileVerifyError::IncompatibleClassChangeError(_)
        ));
        assert!(matches!(
            ctx.failed_load_error(JavaStr::try_from_str("a/Ve")?),
            ClassfileVerifyError::VerifyError(_)
        ));
        assert!(matches!(
            ctx.failed_load_error(JavaStr::try_from_str("a/Unrecorded")?),
            ClassfileVerifyError::NoClassDefFoundError(_)
        ));
        Ok(())
    }

    #[test]
    fn test_verification_failure_to_error_maps_all_variants() {
        let cases = [
            ErrorClass::ClassFormatError,
            ErrorClass::UnsupportedClassVersionError,
            ErrorClass::NoClassDefFoundError,
            ErrorClass::IllegalAccessError,
            ErrorClass::IncompatibleClassChangeError,
            ErrorClass::VerifyError,
        ];
        for error_class in cases {
            let failure = VerificationFailure::new(error_class, "detail".to_string());
            let err = Thread::verification_failure_to_error("pkg/Test", &failure);
            assert!(matches!(err, crate::Error::JavaError(_)));
        }
    }

    #[tokio::test]
    async fn test_map_demand_load_error_variants_and_throwables() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let name = JavaStr::try_from_str("pkg/Target")?;

        assert_eq!(
            Thread::map_demand_load_error(name, &NoClassDefFoundError("m".into()).into())
                .error_class,
            ErrorClass::NoClassDefFoundError
        );
        assert_eq!(
            Thread::map_demand_load_error(name, &ClassFormatError("m".into()).into()).error_class,
            ErrorClass::ClassFormatError
        );
        assert_eq!(
            Thread::map_demand_load_error(name, &UnsupportedClassVersionError("m".into()).into())
                .error_class,
            ErrorClass::UnsupportedClassVersionError
        );
        assert_eq!(
            Thread::map_demand_load_error(name, &IllegalAccessError("m".into()).into()).error_class,
            ErrorClass::IllegalAccessError
        );
        assert_eq!(
            Thread::map_demand_load_error(name, &IncompatibleClassChangeError("m".into()).into())
                .error_class,
            ErrorClass::IncompatibleClassChangeError
        );
        assert_eq!(
            Thread::map_demand_load_error(name, &VerifyError("m".into()).into()).error_class,
            ErrorClass::VerifyError
        );
        assert_eq!(
            Thread::map_demand_load_error(name, &crate::Error::UnsupportedClassFileVersion(99))
                .error_class,
            ErrorClass::UnsupportedClassVersionError
        );
        assert_eq!(
            Thread::map_demand_load_error(
                name,
                &crate::Error::ClassLoaderError(ristretto_classloader::Error::ClassFileError(
                    ristretto_classfile::Error::InvalidMagicNumber(0)
                ))
            )
            .error_class,
            ErrorClass::ClassFormatError
        );
        assert_eq!(
            Thread::map_demand_load_error(name, &crate::Error::InternalError("other".into()))
                .error_class,
            ErrorClass::NoClassDefFoundError
        );

        let throwable_cases = [
            ("java/lang/ClassFormatError", ErrorClass::ClassFormatError),
            (
                "java/lang/UnsupportedClassVersionError",
                ErrorClass::UnsupportedClassVersionError,
            ),
            (
                "java/lang/IllegalAccessError",
                ErrorClass::IllegalAccessError,
            ),
            (
                "java/lang/IncompatibleClassChangeError",
                ErrorClass::IncompatibleClassChangeError,
            ),
            ("java/lang/VerifyError", ErrorClass::VerifyError),
            (
                "java/lang/NoClassDefFoundError",
                ErrorClass::NoClassDefFoundError,
            ),
            (
                "java/lang/RuntimeException",
                ErrorClass::NoClassDefFoundError,
            ),
        ];
        for (class_name, expected) in throwable_cases {
            let throwable = thread
                .object(
                    class_name,
                    "Ljava/lang/String;",
                    &[ristretto_classloader::Value::Object(None)],
                )
                .await?;
            let mapped = Thread::map_demand_load_error(name, &crate::Error::Throwable(throwable));
            assert_eq!(mapped.error_class, expected, "class_name={class_name}");
        }
        Ok(())
    }

    #[test]
    fn test_verification_context_propagates_attempted_load_failures() -> Result<()> {
        let cls = dummy_class("pkg/Sub")?;
        let resolved = HashMap::new();
        let mut attempted = HashSet::new();
        attempted.insert("pkg/Missing".to_string());
        attempted.insert("pkg/BadTarget".to_string());
        let mut failed = HashMap::new();
        failed.insert(
            "pkg/BadTarget".to_string(),
            VerificationFailure::new(ErrorClass::ClassFormatError, "bad".to_string()),
        );
        let ctx = RuntimeVerificationContext {
            class: &cls,
            resolved: &resolved,
            attempted: &attempted,
            failed: &failed,
            missing: RefCell::new(Vec::new()),
        };

        let missing = JavaStr::try_from_str("pkg/Missing")?;
        let bad = JavaStr::try_from_str("pkg/BadTarget")?;
        let unattempted = JavaStr::try_from_str("pkg/Unattempted")?;

        assert!(matches!(
            ctx.is_subclass(missing, bad),
            Err(ClassfileVerifyError::NoClassDefFoundError(_))
        ));
        assert!(matches!(
            ctx.is_assignable(bad, missing),
            Err(ClassfileVerifyError::ClassFormatError(_))
        ));
        assert!(matches!(
            ctx.is_assignable(cls.java_name(), missing),
            Err(ClassfileVerifyError::NoClassDefFoundError(_))
        ));
        assert!(matches!(
            ctx.common_superclass(missing, bad),
            Err(ClassfileVerifyError::NoClassDefFoundError(_))
        ));
        assert!(matches!(
            ctx.common_superclass(cls.java_name(), bad),
            Err(ClassfileVerifyError::ClassFormatError(_))
        ));
        assert!(matches!(ctx.is_assignable(unattempted, missing), Ok(true)));
        let access = MemberAccess {
            instruction: &Instruction::Invokevirtual(1),
            current_class: cls.java_name(),
            owner: bad,
            name: JavaStr::try_from_str("m")?,
            descriptor: JavaStr::try_from_str("()V")?,
            receiver: Some(JavaStr::try_from_str("Lpkg/Other;")?),
        };
        assert!(ctx.verify_member_access(&access).is_ok());
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "covers verification assignability, common superclass, and protected access"
    )]
    #[tokio::test]
    async fn test_verification_context_assignable_common_superclass_and_protected_access()
    -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let obj_cls = thread.class("java/lang/Object").await?;
        let num_cls = thread.class("java/lang/Number").await?;
        let int_cls = thread.class("java/lang/Integer").await?;
        let long_cls = thread.class("java/lang/Long").await?;
        let str_cls = thread.class("java/lang/String").await?;
        let cs_cls = thread.class("java/lang/CharSequence").await?;

        // Build a cross-package subclass of a protected-declaring base class
        let mut base_cp = ConstantPool::default();
        let base_this = base_cp.add_class("p1/ProtBase")?;
        let base_super = base_cp.add_class("java/lang/Object")?;
        let pf_name = base_cp.add_utf8("protField")?;
        let pf_desc = base_cp.add_utf8("I")?;
        let method_name = base_cp.add_utf8("protMethod")?;
        let method_desc = base_cp.add_utf8("()V")?;
        let base_cls = Class::from(
            None,
            ClassFile {
                constant_pool: base_cp,
                this_class: base_this,
                super_class: base_super,
                fields: vec![ristretto_classfile::Field {
                    access_flags: FieldAccessFlags::PROTECTED,
                    name_index: pf_name,
                    descriptor_index: pf_desc,
                    field_type: ristretto_classfile::FieldType::Base(
                        ristretto_classfile::BaseType::Int,
                    ),
                    attributes: Vec::new(),
                }],
                methods: vec![ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PROTECTED,
                    name_index: method_name,
                    descriptor_index: method_desc,
                    attributes: Vec::new(),
                }],
                ..Default::default()
            },
        )?;
        base_cls.set_parent(Some(obj_cls.clone()))?;

        let mut sub_cp = ConstantPool::default();
        let sub_this = sub_cp.add_class("p2/ProtSub")?;
        let sub_super = sub_cp.add_class("p1/ProtBase")?;
        let sub_cls = Class::from(
            None,
            ClassFile {
                constant_pool: sub_cp,
                this_class: sub_this,
                super_class: sub_super,
                ..Default::default()
            },
        )?;
        sub_cls.set_parent(Some(base_cls.clone()))?;

        let mut resolved = HashMap::new();
        for cls in [
            &obj_cls, &num_cls, &int_cls, &long_cls, &str_cls, &cs_cls, &base_cls, &sub_cls,
        ] {
            resolved.insert(cls.name().to_string(), cls.clone());
        }
        let attempted = HashSet::new();
        let failed = HashMap::new();
        let ctx = RuntimeVerificationContext {
            class: &sub_cls,
            resolved: &resolved,
            attempted: &attempted,
            failed: &failed,
            missing: RefCell::new(Vec::new()),
        };

        // is_assignable: array -> Object/Cloneable/Serializable/array/non-array; non-array -> array; interface; class hierarchy
        let arr = JavaStr::try_from_str("[I")?;
        let arr2 = JavaStr::try_from_str("[Ljava/lang/String;")?;
        let cloneable = JavaStr::try_from_str("java/lang/Cloneable")?;
        let serializable = JavaStr::try_from_str("java/io/Serializable")?;
        assert!(matches!(ctx.is_assignable(cloneable, arr), Ok(true)));
        assert!(matches!(ctx.is_assignable(serializable, arr), Ok(true)));
        assert!(matches!(ctx.is_assignable(arr2, arr), Ok(true)));
        assert!(matches!(
            ctx.is_assignable(str_cls.java_name(), arr),
            Ok(false)
        ));
        assert!(matches!(
            ctx.is_assignable(arr, str_cls.java_name()),
            Ok(false)
        ));
        assert!(matches!(
            ctx.is_assignable(cs_cls.java_name(), int_cls.java_name()),
            Ok(true)
        ));
        assert!(matches!(
            ctx.is_assignable(num_cls.java_name(), int_cls.java_name()),
            Ok(true)
        ));
        assert!(matches!(
            ctx.is_assignable(int_cls.java_name(), str_cls.java_name()),
            Ok(false)
        ));

        // is_subclass with arrays
        assert!(matches!(
            ctx.is_subclass(arr, num_cls.java_name()),
            Ok(false)
        ));
        assert!(matches!(
            ctx.is_subclass(int_cls.java_name(), num_cls.java_name()),
            Ok(true)
        ));

        // common_superclass: equal, Object, array, Integer & Long -> Number, Integer & String -> Object
        assert_eq!(
            ctx.common_superclass(int_cls.java_name(), int_cls.java_name())
                .ok()
                .map(|s| s.to_str_lossy().into_owned())
                .as_deref(),
            Some("java/lang/Integer")
        );
        assert_eq!(
            ctx.common_superclass(arr, int_cls.java_name())
                .ok()
                .map(|s| s.to_str_lossy().into_owned())
                .as_deref(),
            Some("java/lang/Object")
        );
        assert_eq!(
            ctx.common_superclass(int_cls.java_name(), long_cls.java_name())
                .ok()
                .map(|s| s.to_str_lossy().into_owned())
                .as_deref(),
            Some("java/lang/Number")
        );
        assert_eq!(
            ctx.common_superclass(int_cls.java_name(), str_cls.java_name())
                .ok()
                .map(|s| s.to_str_lossy().into_owned())
                .as_deref(),
            Some("java/lang/Object")
        );

        // verify_member_access: non-member op, same receiver, array.clone(), cross-package protected field & method
        let nop_acc = MemberAccess {
            instruction: &Instruction::Invokestatic(1),
            current_class: sub_cls.java_name(),
            owner: base_cls.java_name(),
            name: JavaStr::try_from_str("protMethod")?,
            descriptor: JavaStr::try_from_str("()V")?,
            receiver: Some(JavaStr::try_from_str("Lp1/ProtBase;")?),
        };
        assert!(ctx.verify_member_access(&nop_acc).is_ok());

        let arr_clone = MemberAccess {
            instruction: &Instruction::Invokevirtual(1),
            current_class: sub_cls.java_name(),
            owner: obj_cls.java_name(),
            name: JavaStr::try_from_str("clone")?,
            descriptor: JavaStr::try_from_str("()Ljava/lang/Object;")?,
            receiver: Some(arr),
        };
        assert!(ctx.verify_member_access(&arr_clone).is_ok());

        // Cross-package protected field access with base_cls receiver -> VerifyError
        let bad_field = MemberAccess {
            instruction: &Instruction::Getfield(1),
            current_class: sub_cls.java_name(),
            owner: base_cls.java_name(),
            name: JavaStr::try_from_str("protField")?,
            descriptor: JavaStr::try_from_str("I")?,
            receiver: Some(JavaStr::try_from_str("Lp1/ProtBase;")?),
        };
        assert!(ctx.verify_member_access(&bad_field).is_err());

        // Cross-package protected method access with base_cls receiver -> VerifyError
        let bad_method = MemberAccess {
            instruction: &Instruction::Invokevirtual(1),
            current_class: sub_cls.java_name(),
            owner: base_cls.java_name(),
            name: JavaStr::try_from_str("protMethod")?,
            descriptor: JavaStr::try_from_str("()V")?,
            receiver: Some(JavaStr::try_from_str("Lp1/ProtBase;")?),
        };
        assert!(ctx.verify_member_access(&bad_method).is_err());
        Ok(())
    }
}
