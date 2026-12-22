//! End-to-end integration tests for Stage-5 Class Data Sharing (CDS) archives:
//! - Dumping a versioned, JDK-fingerprinted archive from a booted Java 25 VM
//! - Cold-loading from the archive under `ShareMode::On` (after clearing `Image` cache)
//! - Safe rejection of corrupted archives under `ShareMode::On`
//! - Safe transparent fallback to cold startup under `ShareMode::Auto`
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

use super::common;

use ristretto_classloader::{JAVA_25_VERSION, Value, runtime};
use ristretto_gc::{Configuration, GarbageCollector};
use ristretto_vm::{ConfigurationBuilder, Result, ShareMode, VM};
use std::sync::Mutex;

/// Serializes process-global `Image` cache eviction across tests in this module when running
/// under multi-threaded `cargo test` with a shared `RISTRETTO_JDK_25_HOME`.
static CDS_CACHE_LOCK: Mutex<()> = Mutex::new(());

/// Recomputes the RCDS v5 4-lane 64-bit word-parallel payload checksum.
fn rcds_checksum_64(data: &[u8]) -> u64 {
    const P1: u64 = 0x9e37_79b1_85eb_ca87;
    const P2: u64 = 0xc2b2_ae3d_27d4_eb4f;
    const P3: u64 = 0x1656_67b1_9e37_79f9;
    const P4: u64 = 0x85eb_ca77_c2b2_ae63;

    let mut s0 = P1 ^ u64::try_from(data.len()).unwrap_or(u64::MAX);
    let mut s1 = P2;
    let mut s2 = P3;
    let mut s3 = P4;

    let (blocks, tail) = data.as_chunks::<32>();
    for block in blocks {
        let v0 = u64::from_le_bytes([
            block[0], block[1], block[2], block[3], block[4], block[5], block[6], block[7],
        ]);
        let v1 = u64::from_le_bytes([
            block[8], block[9], block[10], block[11], block[12], block[13], block[14], block[15],
        ]);
        let v2 = u64::from_le_bytes([
            block[16], block[17], block[18], block[19], block[20], block[21], block[22], block[23],
        ]);
        let v3 = u64::from_le_bytes([
            block[24], block[25], block[26], block[27], block[28], block[29], block[30], block[31],
        ]);
        s0 = (s0 ^ v0.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1);
        s1 = (s1 ^ v1.wrapping_mul(P3)).rotate_left(31).wrapping_mul(P2);
        s2 = (s2 ^ v2.wrapping_mul(P4)).rotate_left(31).wrapping_mul(P3);
        s3 = (s3 ^ v3.wrapping_mul(P1)).rotate_left(31).wrapping_mul(P4);
    }

    let mut hash = s0
        .rotate_left(1)
        .wrapping_add(s1.rotate_left(7))
        .wrapping_add(s2.rotate_left(12))
        .wrapping_add(s3.rotate_left(18));

    let (words, rem) = tail.as_chunks::<8>();
    for word in words {
        let v = u64::from_le_bytes(*word);
        hash ^= v.wrapping_mul(P2);
        hash = hash.rotate_left(27).wrapping_mul(P1);
    }
    for &byte in rem {
        hash ^= u64::from(byte).wrapping_mul(P3);
        hash = hash.rotate_left(11).wrapping_mul(P1);
    }

    hash ^= hash >> 33;
    hash = hash.wrapping_mul(P2);
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(P3);
    hash ^ (hash >> 32)
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end CDS test covering dump, strict cold reload, corruption rejection, and Auto fallback"
)]
#[test]
fn cds_archive_dump_reload_and_fallback() -> Result<()> {
    let _guard = CDS_CACHE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let java_home = common::java::home(JAVA_25_VERSION)?;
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
            .java_home(java_home.clone())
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
        drop(auto_vm);

        // 5. Dumping from a VM with non-standard module flags (`--limit-modules`) must be rejected
        //    so non-standard module graphs cannot poison standard JDK-fingerprinted archives.
        let limited_gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(32 * 1024 * 1024)
                .threads(1)
                .build(),
        );
        let limited_cfg = ConfigurationBuilder::new()
            .java_home(java_home.clone())
            .interpreted(true)
            .limit_module("java.base")
            .garbage_collector(limited_gc)
            .build()?;
        let limited_vm = VM::new(limited_cfg).await?;
        assert!(
            limited_vm
                .dump_class_data_archive(&temp.path().join("limited.rcds"))
                .await
                .is_err(),
            "dump_class_data_archive must reject VMs with non-standard module configuration"
        );
        drop(limited_vm);

        // 6. An archive with a valid outer checksum and valid Sections 1 & 3, but corrupt Section 2,
        //    must fail VM startup eagerly under `ShareMode::On`.
        let mut bad_sec2 = std::fs::read(&archive_path)?;
        // Parse header to locate payload_start + sec2_rel and recompute the RCDS v5 checksum.
        let ver_len_pos = 8 + 4 + 4 + 8 + 8 + 4;
        let ver_len_bytes: [u8; 4] = bad_sec2
            .get(ver_len_pos..ver_len_pos + 4)
            .expect("ver_len slice")
            .try_into()
            .expect("ver_len");
        let ver_len = usize::try_from(u32::from_le_bytes(ver_len_bytes)).expect("ver_len usize");
        let checksum_pos = ver_len_pos + 4 + ver_len;
        let payload_start = checksum_pos + 8;
        let orig_checksum_bytes: [u8; 8] = bad_sec2
            .get(checksum_pos..checksum_pos + 8)
            .expect("checksum slice")
            .try_into()
            .expect("checksum");
        let orig_checksum = u64::from_le_bytes(orig_checksum_bytes);
        let orig_payload = bad_sec2.get(payload_start..).expect("payload slice");
        assert_eq!(
            rcds_checksum_64(orig_payload),
            orig_checksum,
            "test checksum helper must match RCDS v5 payload checksum"
        );
        let sec2_rel_bytes: [u8; 8] = bad_sec2
            .get(payload_start..payload_start + 8)
            .expect("sec2_rel slice")
            .try_into()
            .expect("sec2_rel");
        let sec2_rel = usize::try_from(u64::from_le_bytes(sec2_rel_bytes)).expect("sec2_rel usize");
        let sec2_abs = payload_start + sec2_rel;
        // Overwrite Section 2 module count with an impossible huge value so decode_section2 fails.
        bad_sec2
            .get_mut(sec2_abs..sec2_abs + 4)
            .expect("sec2 mod_count slice")
            .copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        let updated_checksum = rcds_checksum_64(bad_sec2.get(payload_start..).expect("payload"));
        bad_sec2
            .get_mut(checksum_pos..checksum_pos + 8)
            .expect("checksum mut slice")
            .copy_from_slice(&updated_checksum.to_le_bytes());
        let bad_sec2_path = temp.path().join("bad_sec2.rcds");
        std::fs::write(&bad_sec2_path, &bad_sec2)?;

        ristretto_classloader::Image::clear_cache_for_path(&jimage_path);
        let bad_sec2_gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(32 * 1024 * 1024)
                .threads(1)
                .build(),
        );
        let bad_sec2_cfg = ConfigurationBuilder::new()
            .java_home(java_home)
            .interpreted(true)
            .class_data_archive(bad_sec2_path)
            .share_mode(ShareMode::On)
            .garbage_collector(bad_sec2_gc)
            .build()?;
        let Err(err) = VM::new(bad_sec2_cfg).await else {
            panic!("ShareMode::On must reject an archive with corrupt Section 2 eagerly");
        };
        let err_msg = err.to_string();
        assert!(
            err_msg.contains("CDS section 2 decode failed"),
            "expected Section 2 decode error, got: {err_msg}"
        );
        assert!(
            !err_msg.contains("checksum mismatch"),
            "archive outer checksum should have validated before Section 2 decode: {err_msg}"
        );

        Ok(())
    })
}

#[test]
fn cds_archive_round_trip_with_major_java_version() -> Result<()> {
    let _guard = CDS_CACHE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let temp = tempfile::tempdir()?;
    let archive_path = temp.path().join("java25_major.rcds");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        // 1. Dump a CDS archive using a major-only `java_version("25")` configuration.
        let dump_gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(32 * 1024 * 1024)
                .threads(1)
                .build(),
        );
        let dump_cfg = ConfigurationBuilder::new()
            .java_version("25")
            .class_data_archive(archive_path.clone())
            .share_mode(ShareMode::Dump)
            .interpreted(true)
            .garbage_collector(dump_gc)
            .build()?;
        let dump_vm = VM::new(dump_cfg).await?;
        let dump_java_home = dump_vm.java_home().clone();
        let dump_java_version = dump_vm.java_version().to_owned();
        let jimage_path = dump_java_home.join("lib").join("modules");
        assert!(
            archive_path.is_file(),
            "ShareMode::Dump with java_version(\"25\") must write CDS archive"
        );
        assert_eq!(
            runtime::resolve_cached_java_home("25"),
            Some((dump_java_home.clone(), dump_java_version.clone())),
            "pre-bootstrap cached JDK resolution must match create_bootstrap_loader version"
        );
        drop(dump_vm);

        // 2. Evict process-wide `Image` cache and strictly reload under identical `java_version("25")`.
        ristretto_classloader::Image::clear_cache_for_path(&jimage_path);
        let on_gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(32 * 1024 * 1024)
                .threads(1)
                .build(),
        );
        let on_cfg = ConfigurationBuilder::new()
            .java_version("25")
            .class_data_archive(archive_path.clone())
            .share_mode(ShareMode::On)
            .interpreted(true)
            .garbage_collector(on_gc)
            .build()?;
        let on_vm = VM::new(on_cfg).await?;
        assert_eq!(on_vm.java_version(), dump_java_version);
        assert!(
            ristretto_classloader::Image::has_cds_loaded(&jimage_path),
            "ShareMode::On must seed jimage cache from CDS archive"
        );
        let sum = on_vm
            .try_invoke(
                "java.lang.Integer",
                "sum(II)I",
                &[Value::Int(19), Value::Int(23)],
            )
            .await?
            .as_i32()?;
        assert_eq!(sum, 42);
        drop(on_vm);

        // 3. Reloading the same archive via `java_home(dump_java_home)` under `ShareMode::On` must
        //    also match the exact same canonical JDK version fingerprint.
        ristretto_classloader::Image::clear_cache_for_path(&jimage_path);
        let home_gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(32 * 1024 * 1024)
                .threads(1)
                .build(),
        );
        let home_cfg = ConfigurationBuilder::new()
            .java_home(dump_java_home)
            .class_data_archive(archive_path)
            .share_mode(ShareMode::On)
            .interpreted(true)
            .garbage_collector(home_gc)
            .build()?;
        let home_vm = VM::new(home_cfg).await?;
        assert_eq!(home_vm.java_version(), dump_java_version);
        drop(home_vm);

        Ok(())
    })
}
