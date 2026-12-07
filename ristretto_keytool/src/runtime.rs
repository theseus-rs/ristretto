use ristretto_classfile::JAVA_8;

pub(crate) const JAVA_8_MAJOR_VERSION: u16 = JAVA_8.java();

pub(crate) fn java_major_version(version: &str) -> Option<u16> {
    let mut components = version.split(['.', 'u']);
    let first = components.next()?.parse().ok()?;
    if first == 1 {
        components.next()?.parse().ok()
    } else {
        Some(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_java_major_versions() {
        assert_eq!(Some(8), java_major_version("8"));
        assert_eq!(Some(8), java_major_version("1.8.0_402"));
        assert_eq!(Some(8), java_major_version("8u402"));
        assert_eq!(Some(11), java_major_version("11.0.33.0.10"));
        assert_eq!(Some(17), java_major_version("17.0.21.0.11"));
        assert_eq!(Some(21), java_major_version("21.0.13.0.11"));
        assert_eq!(Some(25), java_major_version("25.0.5.0.10"));
        assert_eq!(None, java_major_version("*"));
    }
}
