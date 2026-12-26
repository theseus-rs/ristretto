//! End-to-end integration tests for Stage-5 Class Data Sharing (CDS) archives across all modular
//! Java LTS releases (11, 17, 21, 25):
//! - Dumping a versioned, JDK-fingerprinted archive from a booted VM
//! - Cold-loading from the archive under `ShareMode::On` (after clearing `Image` cache)
//! - Safe rejection of corrupted archives under `ShareMode::On`
//! - Safe transparent fallback to cold startup under `ShareMode::Auto`
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

use super::common;

use ristretto_classloader::{
    JAVA_11_VERSION, JAVA_17_VERSION, JAVA_21_VERSION, JAVA_25_VERSION, Value,
};
use ristretto_gc::{Configuration, GarbageCollector};
use ristretto_vm::{ConfigurationBuilder, Result, ShareMode, VM};

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end CDS test covering dump, strict cold reload, corruption rejection, and Auto fallback"
)]
fn run_cds_archive_dump_reload_and_fallback(java_version: &str) -> Result<()> {
    let java_home = common::java::home(java_version)?;
    let jimage_path = java_home.join("lib").join("modules");
    let temp = tempfile::tempdir()?;
    let archive_path = temp.path().join("ristretto_test.rcds");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        // 1. Boot a VM with `ShareMode::Dump` so `VM::new` automatically writes a CDS archive,
        //    and also verify explicit `dump_class_data_archive` stats.
        let dump_gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(32 * 1024 * 1024)
                .threads(1)
                .build(),
        );
        let auto_dump_path = temp.path().join("auto_dump.rcds");
        let dump_cfg = ConfigurationBuilder::new()
            .java_home(java_home.clone())
            .class_data_archive(auto_dump_path.clone())
            .share_mode(ShareMode::Dump)
            .interpreted(true)
            .garbage_collector(dump_gc)
            .build()?;
        let dump_vm = VM::new(dump_cfg).await?;
        assert!(
            auto_dump_path.is_file(),
            "ShareMode::Dump must write CDS archive during VM::new"
        );
        let stats = dump_vm.dump_class_data_archive(&archive_path).await?;
        assert!(stats.modules > 10, "expected JDK modules in CDS archive");
        assert!(stats.packages > 100, "expected JDK packages in CDS archive");
        assert!(
            stats.resolved_modules > 10,
            "expected resolved JPMS modules in CDS archive"
        );
        assert!(
            stats.classes > 50,
            "expected loaded bootstrap classes in CDS archive"
        );
        assert!(archive_path.is_file(), "CDS archive file must be created");
        drop(dump_vm);

        // 2. Evict process-wide `Image` cache and cold-boot strictly with `ShareMode::On`.
        ristretto_classloader::Image::clear_cache_for_path(&jimage_path);
        let load_gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(32 * 1024 * 1024)
                .threads(1)
                .build(),
        );
        let load_cfg = ConfigurationBuilder::new()
            .java_home(java_home.clone())
            .interpreted(true)
            .class_data_archive(archive_path.clone())
            .share_mode(ShareMode::On)
            .garbage_collector(load_gc)
            .build()?;
        let load_vm = VM::new(load_cfg).await?;
        let sum = load_vm
            .try_invoke(
                "java.lang.Integer",
                "sum(II)I",
                &[Value::Int(19), Value::Int(23)],
            )
            .await?
            .as_i32()?;
        assert_eq!(sum, 42);
        drop(load_vm);

        // 3. Corrupt the archive checksum; `ShareMode::On` must reject cleanly.
        let mut corrupted = std::fs::read(&archive_path)?;
        if let Some(last) = corrupted.last_mut() {
            *last ^= 0x5A;
        }
        let bad_path = temp.path().join("corrupted.rcds");
        std::fs::write(&bad_path, corrupted)?;

        ristretto_classloader::Image::clear_cache_for_path(&jimage_path);
        let strict_gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(32 * 1024 * 1024)
                .threads(1)
                .build(),
        );
        let strict_cfg = ConfigurationBuilder::new()
            .java_home(java_home.clone())
            .interpreted(true)
            .class_data_archive(bad_path.clone())
            .share_mode(ShareMode::On)
            .garbage_collector(strict_gc)
            .build()?;
        assert!(
            VM::new(strict_cfg).await.is_err(),
            "ShareMode::On must reject corrupted CDS archive"
        );

        // 4. `ShareMode::Auto` must fall back transparently on a corrupted archive.
        ristretto_classloader::Image::clear_cache_for_path(&jimage_path);
        let auto_gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(32 * 1024 * 1024)
                .threads(1)
                .build(),
        );
        let auto_cfg = ConfigurationBuilder::new()
            .java_home(java_home)
            .interpreted(true)
            .class_data_archive(bad_path)
            .share_mode(ShareMode::Auto)
            .garbage_collector(auto_gc)
            .build()?;
        let auto_vm = VM::new(auto_cfg).await?;
        let val = auto_vm
            .try_invoke(
                "java.lang.Math",
                "max(II)I",
                &[Value::Int(7), Value::Int(99)],
            )
            .await?
            .as_i32()?;
        assert_eq!(val, 99);

        Ok(())
    })
}

#[test]
fn cds_archive_dump_reload_and_fallback_java11() -> Result<()> {
    run_cds_archive_dump_reload_and_fallback(JAVA_11_VERSION)
}

#[test]
fn cds_archive_dump_reload_and_fallback_java17() -> Result<()> {
    run_cds_archive_dump_reload_and_fallback(JAVA_17_VERSION)
}

#[test]
fn cds_archive_dump_reload_and_fallback_java21() -> Result<()> {
    run_cds_archive_dump_reload_and_fallback(JAVA_21_VERSION)
}

#[test]
fn cds_archive_dump_reload_and_fallback() -> Result<()> {
    run_cds_archive_dump_reload_and_fallback(JAVA_25_VERSION)
}
