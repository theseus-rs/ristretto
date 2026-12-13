//! Java source language versions (1.0 through 25) and JVM class-file target versions.

use ristretto_classfile::{
    JAVA_1_0_2, JAVA_1_1, JAVA_1_2, JAVA_1_3, JAVA_1_4, JAVA_5, JAVA_6, JAVA_7, JAVA_8, JAVA_9,
    JAVA_10, JAVA_11, JAVA_12, JAVA_13, JAVA_14, JAVA_15, JAVA_16, JAVA_17, JAVA_18, JAVA_19,
    JAVA_20, JAVA_21, JAVA_22, JAVA_23, JAVA_24, JAVA_25, Version as ClassFileVersion,
};
use std::fmt::{self, Display, Formatter};
use std::str::FromStr;

/// Java source language version (Java 1.0 through Java 25).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Default)]
pub enum SourceVersion {
    /// Java 1.0 (`-source 1.0`).
    Java1_0,
    /// Java 1.1 (`-source 1.1`).
    Java1_1,
    /// Java 1.2 (`-source 1.2`).
    Java1_2,
    /// Java 1.3 (`-source 1.3`).
    Java1_3,
    /// Java 1.4 (`-source 1.4`): `assert` keyword.
    Java1_4,
    /// Java 5 (`-source 1.5` / `5`): generics, annotations, enums, varargs, autoboxing, enhanced-for, static imports.
    Java5,
    /// Java 6 (`-source 1.6` / `6`).
    Java6,
    /// Java 7 (`-source 1.7` / `7`): diamond, string switch, try-with-resources, multi-catch, binary literals, underscores.
    Java7,
    /// Java 8 (`-source 1.8` / `8`): lambdas, method references, default/static interface methods, type annotations, repeating annotations.
    Java8,
    /// Java 9 (`--release 9`): JPMS modules, private interface methods, effectively-final try-with-resources, diamond on anonymous classes, `_` reserved.
    Java9,
    /// Java 10 (`--release 10`): local-variable type inference (`var`).
    Java10,
    /// Java 11 (`--release 11`): `var` in lambda parameters, nest-based access control.
    Java11,
    /// Java 12 (`--release 12`).
    Java12,
    /// Java 13 (`--release 13`).
    Java13,
    /// Java 14 (`--release 14`): switch expressions & `yield`.
    Java14,
    /// Java 15 (`--release 15`): text blocks (`"""`).
    Java15,
    /// Java 16 (`--release 16`): records, pattern matching for `instanceof`, static members in inner classes.
    Java16,
    /// Java 17 (`--release 17`): sealed classes (`sealed`, `non-sealed`, `permits`), strictfp always.
    Java17,
    /// Java 18 (`--release 18`).
    Java18,
    /// Java 19 (`--release 19`).
    Java19,
    /// Java 20 (`--release 20`).
    Java20,
    /// Java 21 (`--release 21`): record patterns, pattern matching for `switch`, guarded patterns (`when`), sequenced collections.
    Java21,
    /// Java 22 (`--release 22`): unnamed variables and patterns (`_`).
    Java22,
    /// Java 23 (`--release 23`).
    Java23,
    /// Java 24 (`--release 24`).
    Java24,
    /// Java 25 (`--release 25`): JEP 511 module import declarations, JEP 512 compact source files & instance main, JEP 513 flexible constructor bodies.
    #[default]
    Java25,
}

impl SourceVersion {
    /// Return the major feature number (`0` for 1.0, `1` for 1.1, ..., `8` for Java 8, ..., `25` for Java 25).
    #[must_use]
    pub const fn feature(self) -> u16 {
        match self {
            Self::Java1_0 => 0,
            Self::Java1_1 => 1,
            Self::Java1_2 => 2,
            Self::Java1_3 => 3,
            Self::Java1_4 => 4,
            Self::Java5 => 5,
            Self::Java6 => 6,
            Self::Java7 => 7,
            Self::Java8 => 8,
            Self::Java9 => 9,
            Self::Java10 => 10,
            Self::Java11 => 11,
            Self::Java12 => 12,
            Self::Java13 => 13,
            Self::Java14 => 14,
            Self::Java15 => 15,
            Self::Java16 => 16,
            Self::Java17 => 17,
            Self::Java18 => 18,
            Self::Java19 => 19,
            Self::Java20 => 20,
            Self::Java21 => 21,
            Self::Java22 => 22,
            Self::Java23 => 23,
            Self::Java24 => 24,
            Self::Java25 => 25,
        }
    }

    /// Construct a [`SourceVersion`] from a Java major version (`8..=25`, or `0..=7` for `1.x`).
    #[must_use]
    pub const fn from_major(major: u16) -> Option<Self> {
        match major {
            0 => Some(Self::Java1_0),
            1 => Some(Self::Java1_1),
            2 => Some(Self::Java1_2),
            3 => Some(Self::Java1_3),
            4 => Some(Self::Java1_4),
            5 => Some(Self::Java5),
            6 => Some(Self::Java6),
            7 => Some(Self::Java7),
            8 => Some(Self::Java8),
            9 => Some(Self::Java9),
            10 => Some(Self::Java10),
            11 => Some(Self::Java11),
            12 => Some(Self::Java12),
            13 => Some(Self::Java13),
            14 => Some(Self::Java14),
            15 => Some(Self::Java15),
            16 => Some(Self::Java16),
            17 => Some(Self::Java17),
            18 => Some(Self::Java18),
            19 => Some(Self::Java19),
            20 => Some(Self::Java20),
            21 => Some(Self::Java21),
            22 => Some(Self::Java22),
            23 => Some(Self::Java23),
            24 => Some(Self::Java24),
            25 => Some(Self::Java25),
            _ => None,
        }
    }

    /// Return the default [`TargetVersion`] corresponding to this source version.
    #[must_use]
    pub const fn default_target(self) -> TargetVersion {
        TargetVersion(self)
    }

    /// Return the single-character `ct.sym` release code (for Java 8..=25).
    #[must_use]
    pub const fn ct_sym_code(self) -> Option<char> {
        match self {
            Self::Java8 => Some('8'),
            Self::Java9 => Some('9'),
            Self::Java10 => Some('A'),
            Self::Java11 => Some('B'),
            Self::Java12 => Some('C'),
            Self::Java13 => Some('D'),
            Self::Java14 => Some('E'),
            Self::Java15 => Some('F'),
            Self::Java16 => Some('G'),
            Self::Java17 => Some('H'),
            Self::Java18 => Some('I'),
            Self::Java19 => Some('J'),
            Self::Java20 => Some('K'),
            Self::Java21 => Some('L'),
            Self::Java22 => Some('M'),
            Self::Java23 => Some('N'),
            Self::Java24 => Some('O'),
            Self::Java25 => Some('P'),
            _ => None,
        }
    }

    /// Return `true` if `strictfp` is recognized as a keyword (Java 1.2+).
    #[must_use]
    pub const fn has_strictfp_keyword(self) -> bool {
        self.feature() >= 2
    }

    /// Return `true` if `assert` is a keyword (Java 1.4+).
    #[must_use]
    pub const fn supports_assert(self) -> bool {
        self.feature() >= 4
    }

    /// Return `true` if Java 5 features (generics, enums, annotations, varargs, autoboxing, enhanced-for, static imports, hex floats) are enabled.
    #[must_use]
    pub const fn supports_generics(self) -> bool {
        self.feature() >= 5
    }

    /// Return `true` if `enum` is a keyword (Java 5+).
    #[must_use]
    pub const fn has_enum_keyword(self) -> bool {
        self.feature() >= 5
    }

    /// Return `true` if Java 7 features (diamond, string switch, try-with-resources, multi-catch, binary literals, underscores) are enabled.
    #[must_use]
    pub const fn supports_java7_features(self) -> bool {
        self.feature() >= 7
    }

    /// Return `true` if Java 8 features (lambdas, method references, default/static interface methods, repeating & type annotations) are enabled.
    #[must_use]
    pub const fn supports_lambdas(self) -> bool {
        self.feature() >= 8
    }

    /// Return `true` if JPMS modules (`module-info.java`), private interface methods, and anonymous diamond are enabled (Java 9+).
    #[must_use]
    pub const fn supports_modules(self) -> bool {
        self.feature() >= 9
    }

    /// Return `true` if `_` is reserved as a keyword rather than a normal identifier (Java 9+).
    #[must_use]
    pub const fn is_underscore_keyword(self) -> bool {
        self.feature() >= 9
    }

    /// Return `true` if `var` local variable type inference is enabled (Java 10+).
    #[must_use]
    pub const fn supports_var(self) -> bool {
        self.feature() >= 10
    }

    /// Return `true` if `var` is allowed in lambda parameters (Java 11+).
    #[must_use]
    pub const fn supports_lambda_var(self) -> bool {
        self.feature() >= 11
    }

    /// Return `true` if switch expressions (`->`, `yield`, multi-constant `case`) are enabled (Java 14+).
    #[must_use]
    pub const fn supports_switch_expressions(self) -> bool {
        self.feature() >= 14
    }

    /// Return `true` if text blocks (`"""`) are enabled (Java 15+).
    #[must_use]
    pub const fn supports_text_blocks(self) -> bool {
        self.feature() >= 15
    }

    /// Return `true` if records, `instanceof` pattern matching, and static members in inner classes are enabled (Java 16+).
    #[must_use]
    pub const fn supports_records(self) -> bool {
        self.feature() >= 16
    }

    /// Return `true` if `sealed`, `non-sealed`, and `permits` are enabled (Java 17+).
    #[must_use]
    pub const fn supports_sealed_classes(self) -> bool {
        self.feature() >= 17
    }

    /// Return `true` if record patterns and pattern matching for `switch` (`when`, `case null`) are enabled (Java 21+).
    #[must_use]
    pub const fn supports_pattern_switch(self) -> bool {
        self.feature() >= 21
    }

    /// Return `true` if unnamed variables and unnamed patterns (`_`) are enabled (Java 22+).
    #[must_use]
    pub const fn supports_unnamed_variables(self) -> bool {
        self.feature() >= 22
    }

    /// Return `true` if JEP 511 module import declarations (`import module M;`) are enabled (Java 25+).
    #[must_use]
    pub const fn supports_module_imports(self) -> bool {
        self.feature() >= 25
    }

    /// Return `true` if JEP 512 compact source files & instance main methods are enabled (Java 25+).
    #[must_use]
    pub const fn supports_compact_source_files(self) -> bool {
        self.feature() >= 25
    }

    /// Return `true` if JEP 513 flexible constructor bodies (statements before `super()`/`this()`) are enabled (Java 25+).
    #[must_use]
    pub const fn supports_flexible_constructors(self) -> bool {
        self.feature() >= 25
    }
}

impl Display for SourceVersion {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Java1_0 => f.write_str("1.0"),
            Self::Java1_1 => f.write_str("1.1"),
            Self::Java1_2 => f.write_str("1.2"),
            Self::Java1_3 => f.write_str("1.3"),
            Self::Java1_4 => f.write_str("1.4"),
            Self::Java5 => f.write_str("5"),
            Self::Java6 => f.write_str("6"),
            Self::Java7 => f.write_str("7"),
            Self::Java8 => f.write_str("8"),
            Self::Java9 => f.write_str("9"),
            Self::Java10 => f.write_str("10"),
            Self::Java11 => f.write_str("11"),
            Self::Java12 => f.write_str("12"),
            Self::Java13 => f.write_str("13"),
            Self::Java14 => f.write_str("14"),
            Self::Java15 => f.write_str("15"),
            Self::Java16 => f.write_str("16"),
            Self::Java17 => f.write_str("17"),
            Self::Java18 => f.write_str("18"),
            Self::Java19 => f.write_str("19"),
            Self::Java20 => f.write_str("20"),
            Self::Java21 => f.write_str("21"),
            Self::Java22 => f.write_str("22"),
            Self::Java23 => f.write_str("23"),
            Self::Java24 => f.write_str("24"),
            Self::Java25 => f.write_str("25"),
        }
    }
}

/// Error returned when parsing an unrecognized Java version string.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("invalid Java version: {0}")]
pub struct ParseVersionError(pub String);

impl FromStr for SourceVersion {
    type Err = ParseVersionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "1.0" => Ok(Self::Java1_0),
            "1.1" => Ok(Self::Java1_1),
            "1.2" => Ok(Self::Java1_2),
            "1.3" => Ok(Self::Java1_3),
            "1.4" => Ok(Self::Java1_4),
            "1.5" | "5" => Ok(Self::Java5),
            "1.6" | "6" => Ok(Self::Java6),
            "1.7" | "7" => Ok(Self::Java7),
            "1.8" | "8" => Ok(Self::Java8),
            "1.9" | "9" => Ok(Self::Java9),
            "1.10" | "10" => Ok(Self::Java10),
            "11" => Ok(Self::Java11),
            "12" => Ok(Self::Java12),
            "13" => Ok(Self::Java13),
            "14" => Ok(Self::Java14),
            "15" => Ok(Self::Java15),
            "16" => Ok(Self::Java16),
            "17" => Ok(Self::Java17),
            "18" => Ok(Self::Java18),
            "19" => Ok(Self::Java19),
            "20" => Ok(Self::Java20),
            "21" => Ok(Self::Java21),
            "22" => Ok(Self::Java22),
            "23" => Ok(Self::Java23),
            "24" => Ok(Self::Java24),
            "25" => Ok(Self::Java25),
            other => Err(ParseVersionError(other.to_string())),
        }
    }
}

/// Target JVM bytecode / class-file version (45.3 through 69.0).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TargetVersion(pub SourceVersion);

impl TargetVersion {
    /// Return the corresponding [`ristretto_classfile::Version`].
    #[must_use]
    pub const fn class_file_version(self) -> ClassFileVersion {
        match self.0 {
            SourceVersion::Java1_0 => JAVA_1_0_2,
            SourceVersion::Java1_1 => JAVA_1_1,
            SourceVersion::Java1_2 => JAVA_1_2,
            SourceVersion::Java1_3 => JAVA_1_3,
            SourceVersion::Java1_4 => JAVA_1_4,
            SourceVersion::Java5 => JAVA_5,
            SourceVersion::Java6 => JAVA_6,
            SourceVersion::Java7 => JAVA_7,
            SourceVersion::Java8 => JAVA_8,
            SourceVersion::Java9 => JAVA_9,
            SourceVersion::Java10 => JAVA_10,
            SourceVersion::Java11 => JAVA_11,
            SourceVersion::Java12 => JAVA_12,
            SourceVersion::Java13 => JAVA_13,
            SourceVersion::Java14 => JAVA_14,
            SourceVersion::Java15 => JAVA_15,
            SourceVersion::Java16 => JAVA_16,
            SourceVersion::Java17 => JAVA_17,
            SourceVersion::Java18 => JAVA_18,
            SourceVersion::Java19 => JAVA_19,
            SourceVersion::Java20 => JAVA_20,
            SourceVersion::Java21 => JAVA_21,
            SourceVersion::Java22 => JAVA_22,
            SourceVersion::Java23 => JAVA_23,
            SourceVersion::Java24 => JAVA_24,
            SourceVersion::Java25 => JAVA_25,
        }
    }

    /// Return the underlying [`SourceVersion`] feature level.
    #[must_use]
    pub const fn feature(self) -> u16 {
        self.0.feature()
    }

    /// Return `true` if `ldc` supports `CONSTANT_Class` directly (Java 5+, classfile 49.0+).
    #[must_use]
    pub const fn supports_ldc_class(self) -> bool {
        self.0.feature() >= 5
    }

    /// Return `true` if `StackMapTable` generation is required (Java 6+, classfile 50.0+).
    #[must_use]
    pub const fn requires_stack_map_table(self) -> bool {
        self.0.feature() >= 6
    }

    /// Return `true` if `invokedynamic` is supported (Java 7+, classfile 51.0+).
    #[must_use]
    pub const fn supports_invokedynamic(self) -> bool {
        self.0.feature() >= 7
    }

    /// Return `true` if `StringConcatFactory` (`invokedynamic`) should be used for string concatenation (Java 9+).
    #[must_use]
    pub const fn uses_indy_string_concat(self) -> bool {
        self.0.feature() >= 9
    }

    /// Return `true` if `NestHost`/`NestMembers` attributes should be emitted (Java 11+, classfile 55.0+).
    #[must_use]
    pub const fn uses_nestmates(self) -> bool {
        self.0.feature() >= 11
    }

    /// Return `true` if `SwitchBootstraps` can be used for pattern/enum switches (Java 21+).
    #[must_use]
    pub const fn supports_switch_bootstraps(self) -> bool {
        self.0.feature() >= 21
    }
}

impl Display for TargetVersion {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.0, f)
    }
}

impl FromStr for TargetVersion {
    type Err = ParseVersionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        SourceVersion::from_str(s).map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_versions() {
        assert_eq!("1.0".parse::<SourceVersion>(), Ok(SourceVersion::Java1_0));
        assert_eq!("1.8".parse::<SourceVersion>(), Ok(SourceVersion::Java8));
        assert_eq!("8".parse::<SourceVersion>(), Ok(SourceVersion::Java8));
        assert_eq!("25".parse::<SourceVersion>(), Ok(SourceVersion::Java25));
        assert!("99".parse::<SourceVersion>().is_err());
        assert_eq!(
            SourceVersion::Java25.default_target().class_file_version(),
            JAVA_25
        );
        assert_eq!(
            SourceVersion::Java1_0.default_target().class_file_version(),
            JAVA_1_0_2
        );
    }
}
