#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_classfile::verifiers::bytecode::{verify_class, VerifierConfig};
use ristretto_classfile::verifiers::context::{MemberAccess, VerificationContext};
use ristretto_classfile::verifiers::error::Result as VerifyResult;
use ristretto_classfile::{ClassFile, JavaStr, JavaString};

struct FuzzContext;

impl VerificationContext for FuzzContext {
    fn verify_member_access(&self, _access: &MemberAccess<'_>) -> VerifyResult<()> {
        Ok(())
    }

    fn is_subclass(&self, subclass: &JavaStr, superclass: &JavaStr) -> VerifyResult<bool> {
        self.is_assignable(superclass, subclass)
    }

    fn is_assignable(&self, target: &JavaStr, source: &JavaStr) -> VerifyResult<bool> {
        Ok(target == source || target == "java/lang/Object")
    }

    fn common_superclass(&self, class1: &JavaStr, class2: &JavaStr) -> VerifyResult<JavaString> {
        if class1 == class2 {
            Ok(class1.to_owned())
        } else {
            Ok(JavaString::from("java/lang/Object"))
        }
    }
}

fuzz_target!(|data: &[u8]| {
    if let Ok(class_file) = ClassFile::from_slice(data) {
        let _ = class_file.verify();
        let _ = verify_class(&class_file, &FuzzContext, &VerifierConfig::default());
    }
});
