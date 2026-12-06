use crate::class_file::ClassFile;
use crate::verifiers::error::{Result, VerifyError};
use crate::{JavaStr, JavaString};

/// Context for resolving constant pool entries.
#[derive(Debug)]
pub struct ConstantPoolResolver<'a> {
    pub(super) class_file: &'a ClassFile<'a>,
}

impl<'a> ConstantPoolResolver<'a> {
    /// Creates a new resolver.
    #[must_use]
    pub fn new(class_file: &'a ClassFile<'_>) -> Self {
        Self { class_file }
    }

    /// Resolves a field reference.
    ///
    /// Returns (`class_name`, `field_name`, `field_descriptor`).
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool reference is invalid.
    pub fn resolve_field_ref(&self, index: u16) -> Result<(JavaString, JavaString, JavaString)> {
        let (class_name, name, descriptor) = self.resolve_field_ref_borrowed(index)?;
        Ok((
            class_name.to_owned(),
            name.to_owned(),
            descriptor.to_owned(),
        ))
    }

    /// Resolve without allocating names when only validating operands.
    pub(crate) fn resolve_field_ref_borrowed(
        &self,
        index: u16,
    ) -> Result<(&'a JavaStr, &'a JavaStr, &'a JavaStr)> {
        let (class_index, name_and_type_index) = self
            .class_file
            .constant_pool
            .try_get_field_ref(index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        let class_name = self
            .class_file
            .constant_pool
            .try_get_class(*class_index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        let (name_index, descriptor_index) = self
            .class_file
            .constant_pool
            .try_get_name_and_type(*name_and_type_index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        let name = self
            .class_file
            .constant_pool
            .try_get_utf8(*name_index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        let descriptor = self
            .class_file
            .constant_pool
            .try_get_utf8(*descriptor_index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        Ok((class_name, name, descriptor))
    }

    /// Resolves a method reference.
    ///
    /// Returns (`class_name`, `method_name`, `method_descriptor`).
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool reference is invalid.
    pub fn resolve_method_ref(&self, index: u16) -> Result<(JavaString, JavaString, JavaString)> {
        let (class_name, name, descriptor) = self.resolve_method_ref_borrowed(index)?;
        Ok((
            class_name.to_owned(),
            name.to_owned(),
            descriptor.to_owned(),
        ))
    }

    /// Resolve without allocating names when only validating operands.
    pub(crate) fn resolve_method_ref_borrowed(
        &self,
        index: u16,
    ) -> Result<(&'a JavaStr, &'a JavaStr, &'a JavaStr)> {
        // Try Methodref first, then InterfaceMethodref
        let (class_index, name_and_type_index) = self
            .class_file
            .constant_pool
            .try_get_method_ref(index)
            .or_else(|_| {
                self.class_file
                    .constant_pool
                    .try_get_interface_method_ref(index)
            })
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        let class_name = self
            .class_file
            .constant_pool
            .try_get_class(*class_index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        let (name_index, descriptor_index) = self
            .class_file
            .constant_pool
            .try_get_name_and_type(*name_and_type_index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        let name = self
            .class_file
            .constant_pool
            .try_get_utf8(*name_index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        let descriptor = self
            .class_file
            .constant_pool
            .try_get_utf8(*descriptor_index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        Ok((class_name, name, descriptor))
    }

    /// Resolves a class reference.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool reference is invalid.
    pub fn resolve_class(&self, index: u16) -> Result<JavaString> {
        self.resolve_class_borrowed(index).map(ToOwned::to_owned)
    }

    pub(crate) fn resolve_class_borrowed(&self, index: u16) -> Result<&'a JavaStr> {
        self.class_file
            .constant_pool
            .try_get_class(index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))
    }

    /// Resolves an `InvokeDynamic` reference.
    ///
    /// Returns the method descriptor.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool reference is invalid.
    pub fn resolve_invoke_dynamic(&self, index: u16) -> Result<JavaString> {
        self.resolve_invoke_dynamic_borrowed(index)
            .map(ToOwned::to_owned)
    }

    pub(crate) fn resolve_invoke_dynamic_borrowed(&self, index: u16) -> Result<&'a JavaStr> {
        let (_bootstrap_index, name_and_type_index) = self
            .class_file
            .constant_pool
            .try_get_invoke_dynamic(index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        let (_, descriptor_index) = self
            .class_file
            .constant_pool
            .try_get_name_and_type(*name_and_type_index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        let descriptor = self
            .class_file
            .constant_pool
            .try_get_utf8(*descriptor_index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        Ok(descriptor)
    }
}
