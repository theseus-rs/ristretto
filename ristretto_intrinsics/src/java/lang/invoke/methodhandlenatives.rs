pub(crate) mod access;
pub(crate) mod bootstrap;
pub(crate) mod callsite;
pub(crate) mod member;
pub(crate) mod resolution;
#[cfg(test)]
mod tests;

pub use access::*;
pub use bootstrap::*;
pub use callsite::*;
pub(super) use member::member_field_offset;
pub use member::*;
pub use resolution::*;

use bitflags::bitflags;

bitflags! {
    /// Member name flags.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct MemberNameFlags: i32 {
        /// method (not constructor)
        const IS_METHOD = 0x0001_0000;
        /// constructor
        const IS_CONSTRUCTOR = 0x0002_0000;
        /// field
        const IS_FIELD = 0x0004_0000;
        /// nested type
        const IS_TYPE = 0x0008_0000;
        /// `@CallerSensitive` annotation detected
        const CALLER_SENSITIVE = 0x001_00000;
        /// trusted final field
        const TRUSTED_FINAL = 0x002_00000;
        /// Search superclasses
        const SUPERCLASSES = 0x0010_0000;
        /// Search interfaces
        const INTERFACES = 0x0020_0000;
        /// refKind
        const REFERENCE_KIND_SHIFT = 24;
        /// `0x0F00_0000 >> REFERENCE_KIND_SHIFT`
        const REFERENCE_KIND_MASK = 0x0F00_0000 >> MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
    }
}

bitflags! {
    /// Lookup mode flags.
    ///
    /// # References
    ///
    /// - [java.lang.invoke.MethodHandles.Lookup fields](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/invoke/MethodHandles.Lookup.html#field-summary)
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct LookupModeFlags: i32 {
        const PUBLIC = 0x0001;
        const PRIVATE = 0x0002;
        const PROTECTED = 0x0004;
        const PACKAGE = 0x0008;
        const MODULE = 0x0010;
        const UNCONDITIONAL = 0x0020;
        const ORIGINAL = 0x0040;
        const TRUSTED = -1;
    }
}
