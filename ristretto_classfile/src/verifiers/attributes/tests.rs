use super::{AttributeContext, AttributeVerificationMode, verify_attribute};
use crate::attributes::Attribute;
use crate::class_file::ClassFile;
use crate::constant::Constant;
use crate::constant_pool::ConstantPool;
use crate::verifiers::error::Result;

mod annotations;
mod core_attributes;
mod modules_and_edges;

fn verify(
    class_file: &ClassFile<'_>,
    attributes: &[Attribute],
    context: AttributeContext<'_>,
) -> Result<()> {
    let location = context.location();
    for (index, attribute) in attributes.iter().enumerate() {
        if location.recognizes(attribute.kind()) {
            verify_attribute(
                class_file,
                attribute,
                &attributes[..index],
                context,
                None,
                AttributeVerificationMode::Strict,
            )?;
        }
    }
    Ok(())
}

fn create_class_file(constants: Vec<Constant<'static>>) -> ClassFile<'static> {
    let mut constant_pool = ConstantPool::default();
    for constant in constants {
        let _ = constant_pool.add(constant);
    }
    ClassFile {
        constant_pool,
        ..Default::default()
    }
}
