//! SHA-256 checksum pinning, GitHub release-body parsing, and digest verification for Amazon
//! Corretto runtime archives.

use crate::runtime::bootstrap::{
    JAVA_8_VERSION, JAVA_11_VERSION, JAVA_17_VERSION, JAVA_21_VERSION, JAVA_25_VERSION,
};
use crate::runtime::util::normalize_os_arch;
use crate::{Error, Result};

/// Pinned SHA-256 checksums for the 5 default Amazon Corretto LTS releases across all supported
/// `(os, arch)` targets.
///
/// Keyed by `(version, normalized_os, normalized_arch, lowercase_sha256)`. Having these compiled
/// in allows downloading any default LTS runtime directly from `corretto.aws` with zero GitHub
/// API calls while still verifying archive integrity before extraction.
pub(crate) const PINNED_CHECKSUMS: &[(&str, &str, &str, &str)] = &[
    // Amazon Corretto 8
    (
        JAVA_8_VERSION,
        "linux",
        "x64",
        "7bc25b00ce9372505168791a56dd6b9452294297502c6ed50137fe2e0700e542",
    ),
    (
        JAVA_8_VERSION,
        "linux",
        "aarch64",
        "3ac4f2ab91e48a9e8cb4816d11ae5108aaf43b641ffded6ed306c47e44fff8f1",
    ),
    (
        JAVA_8_VERSION,
        "alpine-linux",
        "x64",
        "e9ab446a188625b27b1feecc8e7b4f4cc08379dc9e2a06ff8729b6c0e5e0b130",
    ),
    (
        JAVA_8_VERSION,
        "alpine-linux",
        "aarch64",
        "fbd21b42529813695450736c988cc31aa421c5a38cecf574126ece530c72d766",
    ),
    (
        JAVA_8_VERSION,
        "macos",
        "x64",
        "00777f05e91dc20e46b1d23cfeefa8a7728fae57badb07e31cc4ec932dac0cc5",
    ),
    (
        JAVA_8_VERSION,
        "macos",
        "aarch64",
        "29e7f27d601f202410b4f421155206c1cd52adb0c94513785a70ddc942b251e1",
    ),
    (
        JAVA_8_VERSION,
        "windows",
        "x64",
        "73aaa322a40c9a9786075618e16384e3cadd83ef9c264ae48cf1afbd4b5f549c",
    ),
    (
        JAVA_8_VERSION,
        "windows",
        "x86",
        "3a49d128c7faca06deaf5684fd6ae4ec669dae91e864cacb7da21bfb56e97965",
    ),
    // Amazon Corretto 11
    (
        JAVA_11_VERSION,
        "linux",
        "x64",
        "4b97a5dbc3fb431bf6fed5f06028bcd5830d9cfc1f30655d87abd9ed74fc301c",
    ),
    (
        JAVA_11_VERSION,
        "linux",
        "aarch64",
        "b7f3a0eb3a062094d3754cc26eab96c5656421721190782bc318cfcbebfd0904",
    ),
    (
        JAVA_11_VERSION,
        "alpine-linux",
        "x64",
        "9f54b2b6a85b50949e3eb02e009962dc889a490b67468aab3765bfce9e8ecd79",
    ),
    (
        JAVA_11_VERSION,
        "alpine-linux",
        "aarch64",
        "1cfa8e08ae85df31adef2cc309055f81639900d918a1b2844eb26d5756325b59",
    ),
    (
        JAVA_11_VERSION,
        "macos",
        "x64",
        "06f25f3ab5f4b3440842ded744ce0c44d12718899f5562d3cd37f772a42ea35b",
    ),
    (
        JAVA_11_VERSION,
        "macos",
        "aarch64",
        "79b8a95fb1cf6424b0053c75bcc260b20e54becc1b6062e3918215edd796db7a",
    ),
    (
        JAVA_11_VERSION,
        "windows",
        "x64",
        "a14687cfc240373b36277d354484ab36a45f7e604f345e7b977b21143c6e9775",
    ),
    (
        JAVA_11_VERSION,
        "windows",
        "x86",
        "a141c0c0c5aea2c197f1380de1fabebca4298463c5f8d7d0745b37f536a95c85",
    ),
    // Amazon Corretto 17
    (
        JAVA_17_VERSION,
        "linux",
        "x64",
        "d8a350b5988f58e6186ddc1db584af170e9d56862816d4a578e9570d85307e2c",
    ),
    (
        JAVA_17_VERSION,
        "linux",
        "aarch64",
        "f58bea1d8fca5788081a438e46997af0fe62491ef29b6ba4d9258cbfe8eeb5bb",
    ),
    (
        JAVA_17_VERSION,
        "alpine-linux",
        "x64",
        "fa46b3b71a1ae8d80c30787f242539a62c6db9a74c186fb15aef20db09a19dab",
    ),
    (
        JAVA_17_VERSION,
        "alpine-linux",
        "aarch64",
        "65dde218b1a241c4d810155db006ba40c67ba6a35baca58b5727864047165823",
    ),
    (
        JAVA_17_VERSION,
        "macos",
        "x64",
        "015521f588ea39cb595a05b8b40ae7151ee6b68ea56813f3011924e2e21cfcb0",
    ),
    (
        JAVA_17_VERSION,
        "macos",
        "aarch64",
        "111f743800958e4b013f46a53c7f86dd43a0815a0ca8407a52ed699d2d855b60",
    ),
    (
        JAVA_17_VERSION,
        "windows",
        "x64",
        "2c8f079d861a42574718085186dccd0a15376dd6922f6abd395b4be436d780c2",
    ),
    // Amazon Corretto 21
    (
        JAVA_21_VERSION,
        "linux",
        "x64",
        "2aaa2a9a43143b20ff0b28c8d0da27407b97dc40b160d9a2f60a26965815e948",
    ),
    (
        JAVA_21_VERSION,
        "linux",
        "aarch64",
        "55751c47c7e3be3b33af43ccdcf3a6f4814d308390b7400477594d421bd16a53",
    ),
    (
        JAVA_21_VERSION,
        "alpine-linux",
        "x64",
        "a671ae063e57662ca230c4f8b17456ad13bf1e8593bd95e6ab80c74d5b8c1aa7",
    ),
    (
        JAVA_21_VERSION,
        "alpine-linux",
        "aarch64",
        "87bb147c89a3d614fbe4d27e62fb324e87685d0c5425dee59af1fa553bc8ba45",
    ),
    (
        JAVA_21_VERSION,
        "macos",
        "x64",
        "83095d9de2fe412151eede49e0373eeb5290bc0b82cc60cedb35e1da2d0a5ecc",
    ),
    (
        JAVA_21_VERSION,
        "macos",
        "aarch64",
        "3e566c5b2760dc4f2199ac68b09a1b7c5381f228a336f3514a1aad4c113d474a",
    ),
    (
        JAVA_21_VERSION,
        "windows",
        "x64",
        "e91d8d38fe7af1e13ddde5c65d6c0cdd62d68fe091e9003464f5b45c422fb683",
    ),
    // Amazon Corretto 25
    (
        JAVA_25_VERSION,
        "linux",
        "x64",
        "8d2be3f035dbdb7f7475e2f7009b7dc20683bfc351ad41064218c8de596c9644",
    ),
    (
        JAVA_25_VERSION,
        "linux",
        "aarch64",
        "9370d3e5bcf0d165e6be4a78c3f6b57160af16d3033319af583800251eb91df2",
    ),
    (
        JAVA_25_VERSION,
        "alpine-linux",
        "x64",
        "2ce3a0fab37f9c6a2232f8b8a672ddb9a0130170144c6b6c49cda779e987f155",
    ),
    (
        JAVA_25_VERSION,
        "alpine-linux",
        "aarch64",
        "b26e8ba8bba55e871902fb276e1ca4c1c5a8a94158796b8ac19af566e42b5a25",
    ),
    (
        JAVA_25_VERSION,
        "macos",
        "x64",
        "e511959cc5a403d47a126925bf5c359a8bec73d7fe486a633b83c336bfa850a5",
    ),
    (
        JAVA_25_VERSION,
        "macos",
        "aarch64",
        "e81e71c375ae39b85f509d31d17e74edc8e4fd7277c375c7b4b77fe26f73f233",
    ),
    (
        JAVA_25_VERSION,
        "windows",
        "x64",
        "7536e55e8cd5f43ad2f91ece72255afb55cd1d467406c3019c49f518675ce24f",
    ),
];

/// Look up a compiled-in SHA-256 hex digest for a pinned Corretto release and platform.
pub(crate) fn pinned_sha256(version: &str, os: &str, arch: &str) -> Option<&'static str> {
    let (normalized_os, normalized_arch) = normalize_os_arch(version, os, arch);
    PINNED_CHECKSUMS
        .iter()
        .find(|&&(entry_version, entry_os, entry_arch, _)| {
            entry_version == version && entry_os == normalized_os && entry_arch == normalized_arch
        })
        .map(|&(_, _, _, sha256)| sha256)
}

/// Format a raw SHA-256 digest byte slice as a lowercase hexadecimal string.
pub(crate) fn format_sha256(digest: &[u8]) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Verify that `actual` matches `expected` SHA-256 hex digest (case-insensitively).
///
/// # Errors
///
/// Returns [`Error::ChecksumMismatch`] when the computed digest does not match `expected`.
pub(crate) fn verify_sha256(file_name: &str, expected: &str, actual: &str) -> Result<()> {
    if is_valid_sha256_hex(expected) && actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(Error::ChecksumMismatch {
            file_name: file_name.to_string(),
            expected: expected.to_ascii_lowercase(),
            actual: actual.to_ascii_lowercase(),
        })
    }
}

/// Return `true` if `value` is a 64-character ASCII hexadecimal string.
pub(crate) fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Return `true` if `text` contains `url` as a complete delimited URL token (excluding suffixes
/// such as `.sig` or unrelated archive names).
pub(crate) fn contains_exact_url(text: &str, url: &str) -> bool {
    text.split(|character: char| {
        character.is_whitespace()
            || matches!(
                character,
                '(' | ')' | '<' | '>' | '[' | ']' | '|' | '"' | '\''
            )
    })
    .any(|token| token == url)
}

/// Extract the lowercase SHA-256 hex digest associated with `url` from a Corretto GitHub release
/// body.
///
/// Supports both Corretto's standard Markdown table rows (e.g. `` `<md5>` /<br /> `<sha256>` ``)
/// and single-line formats, while ignoring signature links (`.sig`), debug-symbol archives, and
/// OS installer packages (`.deb`, `.rpm`, `.pkg`, `.msi`).
pub(crate) fn extract_sha256_from_body(body: &str, url: &str) -> Option<String> {
    for line in body.lines() {
        if !contains_exact_url(line, url) {
            continue;
        }
        if line.contains('|') {
            let mut cells = line.split('|');
            let mut found_url_cell = false;
            for cell in &mut cells {
                if contains_exact_url(cell, url) {
                    found_url_cell = true;
                    break;
                }
            }
            if !found_url_cell {
                continue;
            }
            for cell in cells {
                if let Some(sha256) = find_sha256_token(cell) {
                    return Some(sha256);
                }
            }
        } else if let Some(sha256) = find_sha256_token(line) {
            return Some(sha256);
        }
    }
    None
}

/// Scan `text` for the first standalone 64-character ASCII hex token and return it in lowercase.
fn find_sha256_token(text: &str) -> Option<String> {
    text.split(|character: char| !character.is_ascii_alphanumeric())
        .find(|token| is_valid_sha256_hex(token))
        .map(str::to_ascii_lowercase)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::bootstrap::ALL_LTS_VERSIONS;
    use std::collections::HashSet;

    #[test]
    fn test_pinned_checksums_cover_all_lts_versions_and_targets() {
        let common_targets = [
            ("linux", "x64"),
            ("linux", "aarch64"),
            ("alpine-linux", "x64"),
            ("alpine-linux", "aarch64"),
            ("macos", "x64"),
            ("macos", "aarch64"),
            ("windows", "x64"),
        ];

        let mut unique_digests = HashSet::new();
        for &version in ALL_LTS_VERSIONS {
            for (os, arch) in common_targets {
                let sha256 = pinned_sha256(version, os, arch);
                assert!(
                    sha256.is_some(),
                    "missing pinned SHA-256 for {version} {os}-{arch}"
                );
                if let Some(digest) = sha256 {
                    assert!(
                        is_valid_sha256_hex(digest),
                        "invalid SHA-256 hex for {version} {os}-{arch}: {digest}"
                    );
                    assert_eq!(
                        digest,
                        digest.to_ascii_lowercase(),
                        "pinned SHA-256 must be lowercase for {version} {os}-{arch}"
                    );
                    assert!(
                        unique_digests.insert(digest),
                        "duplicate pinned SHA-256 digest {digest}"
                    );
                }
            }
        }

        // Java 8 and 11 also publish Windows x86 archives.
        for version in [JAVA_8_VERSION, JAVA_11_VERSION] {
            let x86 = pinned_sha256(version, "windows", "x86");
            let x64 = pinned_sha256(version, "windows", "x64");
            assert!(x86.is_some(), "missing windows-x86 SHA-256 for {version}");
            assert_ne!(x86, x64);
            if let Some(digest) = x86 {
                assert!(is_valid_sha256_hex(digest));
                assert_eq!(digest, digest.to_ascii_lowercase());
                assert!(unique_digests.insert(digest));
            }
        }

        // Java 17/21/25 normalize windows-x86 requests to windows-x64.
        for version in [JAVA_17_VERSION, JAVA_21_VERSION, JAVA_25_VERSION] {
            assert_eq!(
                pinned_sha256(version, "windows", "x86"),
                pinned_sha256(version, "windows", "x64")
            );
        }

        // Every entry in PINNED_CHECKSUMS is valid 64-char lowercase hex.
        for &(version, os, arch, digest) in PINNED_CHECKSUMS {
            assert!(
                is_valid_sha256_hex(digest) && digest == digest.to_ascii_lowercase(),
                "invalid pinned entry ({version}, {os}, {arch}): {digest}"
            );
        }

        assert_eq!(pinned_sha256("21.0.0.0.0", "linux", "x64"), None);
    }

    #[test]
    fn test_extract_sha256_corretto_markdown_table_formats() {
        let body = indoc::indoc! {"
            ### Download Links
            |Platform|Type|Download Link|Checksum (MD5) / Checksum (SHA256)|Sig File|
            |---|---|---|---|---|
            |[Linux x64](https://docs.aws.amazon.com/corretto/latest/corretto-8-ug/generic-linux-install.html)|JDK|[java-1.8.0-amazon-corretto-jdk_8.514.01-1_amd64.deb](https://corretto.aws/downloads/resources/8.514.01.1/java-1.8.0-amazon-corretto-jdk_8.514.01-1_amd64.deb)|`1d28e45947c9a11b1dc73f9866b1dbec` /<br /> `c56ec16fffb9d32a2d6fd9976ca340e77fd64151fec84a6c5c75e20453f12aaa`||
            |[Linux x64](https://docs.aws.amazon.com/corretto/latest/corretto-8-ug/generic-linux-install.html)|JDK|[java-1.8.0-amazon-corretto-devel-1.8.0_514.b01-1.x86_64.rpm](https://corretto.aws/downloads/resources/8.514.01.1/java-1.8.0-amazon-corretto-devel-1.8.0_514.b01-1.x86_64.rpm)|`0149e44e0b4668346271b042f7e4c34a` /<br /> `dce2f6c64c5e60c0505858944c0d8898fd7d81a8e911b297d6fc935eb6c7bd91`||
            |[Linux x64](https://docs.aws.amazon.com/corretto/latest/corretto-8-ug/generic-linux-install.html)|JDK|[amazon-corretto-8.514.01.1-linux-x64.tar.gz](https://corretto.aws/downloads/resources/8.514.01.1/amazon-corretto-8.514.01.1-linux-x64.tar.gz)|`a603aa1d81d4a9a11e229b07416e3899` /<br /> `7bc25b00ce9372505168791a56dd6b9452294297502c6ed50137fe2e0700e542`|[Download](https://corretto.aws/downloads/resources/8.514.01.1/amazon-corretto-8.514.01.1-linux-x64.tar.gz.sig)|
            |[Linux x64](https://docs.aws.amazon.com/corretto/latest/corretto-8-ug/generic-linux-install.html)|[amazon-corretto-debugsymbols-8.514.01.1-linux-x64.tar.gz](https://corretto.aws/downloads/resources/8.514.01.1/amazon-corretto-debugsymbols-8.514.01.1-linux-x64.tar.gz)|`83f4711a07166b251ed78608b65a6393` /<br /> `6b106ac0501247f9f5acd32d652596743a8ed78cc6ac412b122919538d397bb7`|[Download](https://corretto.aws/downloads/resources/8.514.01.1/amazon-corretto-debugsymbols-8.514.01.1-linux-x64.tar.gz.sig)|
            |[Windows x64](https://docs.aws.amazon.com/corretto/latest/corretto-8-ug/windows-install.html)|JDK|[amazon-corretto-8.514.01.1-windows-x64-jdk.zip](https://corretto.aws/downloads/resources/8.514.01.1/amazon-corretto-8.514.01.1-windows-x64-jdk.zip)|`73AAA322A40C9A9786075618E16384E3CADD83EF9C264AE48CF1AFBD4B5F549C`|[Download](https://corretto.aws/downloads/resources/8.514.01.1/amazon-corretto-8.514.01.1-windows-x64-jdk.zip.sig)|
        "};

        assert_eq!(
            extract_sha256_from_body(
                body,
                "https://corretto.aws/downloads/resources/8.514.01.1/amazon-corretto-8.514.01.1-linux-x64.tar.gz"
            ),
            Some("7bc25b00ce9372505168791a56dd6b9452294297502c6ed50137fe2e0700e542".to_string())
        );

        // Single-line SHA-256 without MD5 and uppercase hex is normalized to lowercase.
        assert_eq!(
            extract_sha256_from_body(
                body,
                "https://corretto.aws/downloads/resources/8.514.01.1/amazon-corretto-8.514.01.1-windows-x64-jdk.zip"
            ),
            Some("73aaa322a40c9a9786075618e16384e3cadd83ef9c264ae48cf1afbd4b5f549c".to_string())
        );

        // Missing platform returns None instead of matching .deb, .rpm, or debugsymbols rows.
        assert_eq!(
            extract_sha256_from_body(
                body,
                "https://corretto.aws/downloads/resources/8.514.01.1/amazon-corretto-8.514.01.1-macosx-aarch64.tar.gz"
            ),
            None
        );
    }

    #[test]
    fn test_extract_sha256_single_line_and_rejects_md5_only_and_sig_links() {
        let single_line = "https://corretto.aws/downloads/resources/21.0.9.10.1/amazon-corretto-21.0.9.10.1-linux-x64.tar.gz 2aaa2a9a43143b20ff0b28c8d0da27407b97dc40b160d9a2f60a26965815e948";
        assert_eq!(
            extract_sha256_from_body(
                single_line,
                "https://corretto.aws/downloads/resources/21.0.9.10.1/amazon-corretto-21.0.9.10.1-linux-x64.tar.gz"
            ),
            Some("2aaa2a9a43143b20ff0b28c8d0da27407b97dc40b160d9a2f60a26965815e948".to_string())
        );

        // Older MD5-only Corretto release row must return None (fail closed).
        let md5_only = "|[Linux x64]|JDK|[amazon-corretto-17.0.0.35.1-linux-x64.tar.gz](https://corretto.aws/downloads/resources/17.0.0.35.1/amazon-corretto-17.0.0.35.1-linux-x64.tar.gz)|`e658fcede95579a2ffb1fa429c56d69c`|[Download](https://corretto.aws/downloads/resources/17.0.0.35.1/amazon-corretto-17.0.0.35.1-linux-x64.tar.gz.sig)|";
        assert_eq!(
            extract_sha256_from_body(
                md5_only,
                "https://corretto.aws/downloads/resources/17.0.0.35.1/amazon-corretto-17.0.0.35.1-linux-x64.tar.gz"
            ),
            None
        );

        // Signature URL must not satisfy a query for the archive URL.
        let sig_only = "|[Linux x64]|JDK|[sig](https://corretto.aws/downloads/resources/21.0.9.10.1/amazon-corretto-21.0.9.10.1-linux-x64.tar.gz.sig)|`2aaa2a9a43143b20ff0b28c8d0da27407b97dc40b160d9a2f60a26965815e948`|";
        assert_eq!(
            extract_sha256_from_body(
                sig_only,
                "https://corretto.aws/downloads/resources/21.0.9.10.1/amazon-corretto-21.0.9.10.1-linux-x64.tar.gz"
            ),
            None
        );
    }

    #[test]
    fn test_verify_sha256() {
        let digest = "8d2be3f035dbdb7f7475e2f7009b7dc20683bfc351ad41064218c8de596c9644";
        assert!(verify_sha256("jdk.tar.gz", digest, digest).is_ok());
        assert!(verify_sha256("jdk.tar.gz", &digest.to_ascii_uppercase(), digest).is_ok());

        let wrong = "0000000000000000000000000000000000000000000000000000000000000000";
        let result = verify_sha256("jdk.tar.gz", digest, wrong);
        assert!(matches!(
            &result,
            Err(Error::ChecksumMismatch {
                file_name,
                expected,
                actual,
            }) if file_name == "jdk.tar.gz" && expected == digest && actual == wrong
        ));

        // Invalid expected digest length fails closed.
        assert!(matches!(
            verify_sha256("jdk.tar.gz", "abcd", "abcd"),
            Err(Error::ChecksumMismatch { .. })
        ));
    }
}
