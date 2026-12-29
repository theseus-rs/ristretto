use ristretto_classfile::JAVA_8;
use ristretto_classloader::runtime;
use ristretto_vm::{Configuration, Error};
use std::path::PathBuf;

pub(crate) const JAVA_8_MAJOR_VERSION: u16 = JAVA_8.java();

pub(crate) async fn java8_tools_jar(
    configuration: &Configuration,
) -> Result<Option<PathBuf>, Error> {
    let (java_home, java_version) = if let Some(java_home) = configuration.java_home() {
        let (_, java_version, _) = runtime::home_class_loader(java_home).await?;
        (java_home.clone(), java_version)
    } else if let Some(java_version) = configuration.java_version() {
        if java_major_version(java_version) != Some(JAVA_8_MAJOR_VERSION) {
            return Ok(None);
        }
        let (java_home, java_version, _) = runtime::version_class_loader(java_version).await?;
        (java_home, java_version)
    } else {
        return Ok(None);
    };

    if java_major_version(&java_version) != Some(JAVA_8_MAJOR_VERSION) {
        return Ok(None);
    }
    let tools_jar = java_home.join("lib").join("tools.jar");
    if tools_jar.is_file() {
        Ok(Some(tools_jar))
    } else {
        Err(Error::InternalError(format!(
            "Java 8 javadoc tools not found at {}",
            tools_jar.display()
        )))
    }
}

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
    use ristretto_vm::ConfigurationBuilder;

    #[test]
    fn test_parse_java_major_versions() {
        assert_eq!(Some(8), java_major_version("8"));
        assert_eq!(Some(8), java_major_version("1.8.0_402"));
        assert_eq!(Some(8), java_major_version("8u402"));
        assert_eq!(Some(11), java_major_version("11.0.33.0.10"));
        assert_eq!(Some(25), java_major_version("25.0.5.0.10"));
        assert_eq!(None, java_major_version("*"));
    }

    fn create_tempdir() -> std::io::Result<tempfile::TempDir> {
        #[cfg(target_family = "wasm")]
        {
            let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".to_string());
            tempfile::tempdir_in(base)
        }
        #[cfg(not(target_family = "wasm"))]
        {
            tempfile::tempdir()
        }
    }

    #[tokio::test(flavor = "current_thread")]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "unit test asserts java8_tools_jar resolution with synthetic JDK homes"
    )]
    async fn test_java8_tools_jar_with_java_home() -> Result<(), Box<dyn std::error::Error>> {
        // Non-Java 8 java_home returns Ok(None).
        let jdk25_dir = create_tempdir()?;
        std::fs::write(jdk25_dir.path().join("version.txt"), "25.0.5\n")?;
        std::fs::create_dir_all(jdk25_dir.path().join("lib"))?;
        std::fs::write(jdk25_dir.path().join("lib").join("modules"), b"")?;
        let jdk25_cfg = ConfigurationBuilder::new()
            .java_home(jdk25_dir.path().to_path_buf())
            .build()?;
        assert_eq!(None, java8_tools_jar(&jdk25_cfg).await?);

        // Java 8 java_home without lib/tools.jar returns Err(InternalError).
        let jdk8_dir = create_tempdir()?;
        std::fs::write(jdk8_dir.path().join("version.txt"), "1.8.0_402\n")?;
        let jdk8_cfg = ConfigurationBuilder::new()
            .java_home(jdk8_dir.path().to_path_buf())
            .build()?;
        let missing_err = java8_tools_jar(&jdk8_cfg)
            .await
            .expect_err("expected missing tools.jar error");
        assert!(
            missing_err
                .to_string()
                .contains("Java 8 javadoc tools not found")
        );

        // Java 8 java_home with lib/tools.jar returns Ok(Some(tools_jar)).
        let lib_dir = jdk8_dir.path().join("lib");
        std::fs::create_dir_all(&lib_dir)?;
        let tools_jar = lib_dir.join("tools.jar");
        std::fs::write(&tools_jar, b"")?;
        assert_eq!(Some(tools_jar), java8_tools_jar(&jdk8_cfg).await?);

        // Non-Java 8 java_version returns Ok(None) without loading a runtime.
        let version25_cfg = ConfigurationBuilder::new().java_version("25").build()?;
        assert_eq!(None, java8_tools_jar(&version25_cfg).await?);
        Ok(())
    }
}
