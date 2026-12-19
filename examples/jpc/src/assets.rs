//! Downloads, SHA-256 verifies, compiles, and caches JPC + `FreeDOS` + Shareware DOOM v1.9
//! into `~/.ristretto/jpc/`.

use crate::fat16::{DosTree, build_fat16_disk_image};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const JPC_ARCHIVE_URL: &str =
    "https://github.com/ianopolous/JPC/archive/58fd48803a4477e4f01a2f42d0346eace3c73b94.zip";
const JPC_ARCHIVE_SHA256: &str = "4bf575b7ed5b6f8ff5c6c21f511081730d345509628920794badd3457d6e63be";
const JPC_ARCHIVE_PREFIX: &str = "JPC-58fd48803a4477e4f01a2f42d0346eace3c73b94/";

const DOOM_ARCHIVE_URL: &str = "https://archive.org/download/doom_20230531/doom_dos.ZIP";
const DOOM_ARCHIVE_SHA256: &str =
    "9ed3172e728d403962f874eaba93b4b973af1e57a8608bd803fc6e02d137fbc6";

const LAUNCHER_JAVA: &str = include_str!("../java/org/ristretto/jpc/RistrettoJpcLauncher.java");

/// Resolves the `~/.ristretto/jpc` cache directory.
pub(crate) fn cache_dir() -> Result<PathBuf, String> {
    if let Ok(override_dir) = std::env::var("RISTRETTO_JPC_CACHE_DIR")
        && !override_dir.trim().is_empty()
    {
        return Ok(PathBuf::from(override_dir));
    }
    let home = dirs::home_dir().ok_or_else(|| "could not determine home directory".to_string())?;
    Ok(home.join(".ristretto").join("jpc"))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

async fn fetch_verified(
    cache_dir: &Path,
    filename: &str,
    url: &str,
    expected_sha256: &str,
) -> Result<PathBuf, String> {
    fs::create_dir_all(cache_dir).map_err(|e| format!("create cache dir: {e}"))?;
    let path = cache_dir.join(filename);
    if path.is_file() {
        let bytes = fs::read(&path).map_err(|e| format!("read cached {filename}: {e}"))?;
        if sha256_hex(&bytes) == expected_sha256 {
            return Ok(path);
        }
    }

    #[expect(clippy::print_stderr, reason = "CLI download progress")]
    {
        eprintln!("Downloading {filename} from {url}...");
    }
    let client = reqwest::Client::builder()
        .user_agent("ristretto-jpc-example/0.36")
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("download {url} failed: {e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "download {url} returned HTTP {}",
            response.status()
        ));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("read response body for {url}: {e}"))?;
    let actual = sha256_hex(&bytes);
    if actual != expected_sha256 {
        return Err(format!(
            "SHA-256 mismatch for {filename}: expected {expected_sha256}, got {actual}"
        ));
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&tmp, &bytes).map_err(|e| format!("write {filename}: {e}"))?;
    fs::rename(&tmp, &path).map_err(|e| format!("finalize {filename}: {e}"))?;
    Ok(path)
}

/// Ensures the compiled `jpc-doom-local.jar` (containing JPC, `RistrettoJpcLauncher`, Bochs BIOS,
/// `FreeDOS` `floppy.img`, and a clean FAT16 `C:` image with Shareware DOOM v1.9) exists in
/// `~/.ristretto/jpc/` and returns its path.
#[expect(clippy::too_many_lines, clippy::print_stderr)]
pub(crate) async fn ensure_jpc_doom_jar(java_home: &Path) -> Result<PathBuf, String> {
    let dir = cache_dir()?;
    let launcher_hash: String = sha256_hex(LAUNCHER_JAVA.as_bytes())
        .chars()
        .take(12)
        .collect();
    let jar_path = dir.join(format!("jpc-doom-local-{launcher_hash}.jar"));
    if jar_path.is_file() {
        return Ok(jar_path);
    }

    let jpc_zip_path = fetch_verified(
        &dir,
        "jpc-58fd48803a44.zip",
        JPC_ARCHIVE_URL,
        JPC_ARCHIVE_SHA256,
    )
    .await?;
    let doom_zip_path = fetch_verified(
        &dir,
        "doom19s-dos.zip",
        DOOM_ARCHIVE_URL,
        DOOM_ARCHIVE_SHA256,
    )
    .await?;

    eprintln!("Building JPC + FreeDOS + Shareware DOOM v1.9 bundle (cached for future runs)...");
    let work = dir.join(format!("build-{}", std::process::id()));
    let src_dir = work.join("src");
    let classes_dir = work.join("classes");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&src_dir).map_err(|e| format!("create src dir: {e}"))?;
    fs::create_dir_all(&classes_dir).map_err(|e| format!("create classes dir: {e}"))?;

    let jpc_bytes = fs::read(&jpc_zip_path).map_err(|e| format!("read jpc zip: {e}"))?;
    let mut jpc_zip =
        ZipArchive::new(Cursor::new(jpc_bytes)).map_err(|e| format!("open jpc zip: {e}"))?;

    let mut java_sources: Vec<PathBuf> = Vec::new();
    let mut resources: Vec<(String, Vec<u8>)> = Vec::new();

    for i in 0..jpc_zip.len() {
        let mut entry = jpc_zip
            .by_index(i)
            .map_err(|e| format!("read zip entry {i}: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry
            .name()
            .map_err(|e| format!("read zip entry name {i}: {e}"))?
            .into_owned();
        let Some(rel) = name.strip_prefix(JPC_ARCHIVE_PREFIX) else {
            continue;
        };
        if let Some(src_rel) = rel.strip_prefix("src/")
            && Path::new(src_rel)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("java"))
            && !src_rel.starts_with("org/jpc/plugins/")
        {
            let dest = src_dir.join(src_rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
            }
            let mut content = Vec::new();
            entry
                .read_to_end(&mut content)
                .map_err(|e| format!("extract {rel}: {e}"))?;
            fs::write(&dest, content).map_err(|e| format!("write {}: {e}", dest.display()))?;
            java_sources.push(dest);
        } else if rel == "resources/images/floppy.img"
            || rel == "resources/bios/bios.bin"
            || rel == "resources/bios/vgabios.bin"
            || rel == "resources/jpc.png"
        {
            let mut buf = Vec::new();
            entry
                .read_to_end(&mut buf)
                .map_err(|e| format!("extract {rel}: {e}"))?;
            resources.push((rel.to_string(), buf));
        }
    }

    // Add Ristretto's lightweight JPC launcher source.
    let launcher_dest = src_dir.join("org/ristretto/jpc/RistrettoJpcLauncher.java");
    if let Some(parent) = launcher_dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir launcher dir: {e}"))?;
    }
    fs::write(&launcher_dest, LAUNCHER_JAVA).map_err(|e| format!("write launcher java: {e}"))?;
    java_sources.push(launcher_dest);

    // Build a clean 16 MiB FAT16 hard-disk image containing only Shareware DOOM v1.9
    // (skipping JPC's bundled dosgames.img, which includes third-party commercial titles).
    let mut tree = DosTree::new();
    tree.insert(
        String::new(),
        vec![(
            "DOOM.BAT".to_string(),
            b"@echo off\r\nc:\r\ncd \\doom\r\ndoom\r\n".to_vec(),
        )],
    );
    let doom_bytes = fs::read(&doom_zip_path).map_err(|e| format!("read doom zip: {e}"))?;
    let mut doom_zip =
        ZipArchive::new(Cursor::new(doom_bytes)).map_err(|e| format!("open doom zip: {e}"))?;
    let mut doom_files = Vec::new();
    for i in 0..doom_zip.len() {
        let mut entry = doom_zip
            .by_index(i)
            .map_err(|e| format!("read doom entry {i}: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let entry_name = entry
            .name()
            .map_err(|e| format!("read doom entry name {i}: {e}"))?
            .into_owned();
        let fname = entry_name
            .rsplit('/')
            .next()
            .unwrap_or(entry_name.as_str())
            .to_ascii_uppercase();
        let mut buf = Vec::new();
        entry
            .read_to_end(&mut buf)
            .map_err(|e| format!("extract doom file {fname}: {e}"))?;
        doom_files.push((fname, buf));
    }
    tree.insert("DOOM".to_string(), doom_files);
    let hda_image = build_fat16_disk_image(&tree)?;
    resources.push(("resources/images/dosgames.img".to_string(), hda_image));

    // Compile JPC + launcher with the resolved JDK's javac (--release 8 for broad compatibility).
    let argfile = work.join("sources.txt");
    let mut arg_text = String::new();
    for path in &java_sources {
        arg_text.push('"');
        arg_text.push_str(&path.to_string_lossy().replace('\\', "/"));
        arg_text.push_str("\"\n");
    }
    fs::write(&argfile, arg_text).map_err(|e| format!("write javac argfile: {e}"))?;

    let javac = if cfg!(windows) {
        java_home.join("bin").join("javac.exe")
    } else {
        java_home.join("bin").join("javac")
    };
    let status = Command::new(&javac)
        .args(["--release", "8", "-nowarn", "-Xlint:none", "-d"])
        .arg(&classes_dir)
        .arg(format!("@{}", argfile.display()))
        .status()
        .map_err(|e| format!("failed to run {}: {e}", javac.display()))?;
    if !status.success() {
        let _ = fs::remove_dir_all(&work);
        return Err(format!("javac failed compiling JPC with status {status}"));
    }

    // Package compiled classes + BIOS + FreeDOS floppy + merged DOOM HDD image into one JAR.
    let tmp_jar = jar_path.with_extension(format!("tmp-{}", std::process::id()));
    {
        let file = fs::File::create(&tmp_jar).map_err(|e| format!("create jar: {e}"))?;
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        writer
            .start_file("META-INF/MANIFEST.MF", opts)
            .map_err(|e| format!("write manifest: {e}"))?;
        writer
            .write_all(
                b"Manifest-Version: 1.0\r\nMain-Class: org.ristretto.jpc.RistrettoJpcLauncher\r\n",
            )
            .map_err(|e| format!("write manifest body: {e}"))?;

        add_directory_to_jar(&mut writer, &classes_dir, &classes_dir, opts)?;
        for (name, data) in &resources {
            writer
                .start_file(name, opts)
                .map_err(|e| format!("write resource {name}: {e}"))?;
            writer
                .write_all(data)
                .map_err(|e| format!("write resource data {name}: {e}"))?;
        }
        writer.finish().map_err(|e| format!("finalize jar: {e}"))?;
    }
    let _ = fs::remove_dir_all(&work);
    fs::rename(&tmp_jar, &jar_path).map_err(|e| format!("rename jar into cache: {e}"))?;
    Ok(jar_path)
}

fn add_directory_to_jar<W: Write + std::io::Seek>(
    writer: &mut ZipWriter<W>,
    root: &Path,
    dir: &Path,
    opts: SimpleFileOptions,
) -> Result<(), String> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("read dir {}: {e}", dir.display()))?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            add_directory_to_jar(writer, root, &path, opts)?;
        } else {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| format!("strip prefix: {e}"))?
                .to_string_lossy()
                .replace('\\', "/");
            let data = fs::read(&path).map_err(|e| format!("read class {rel}: {e}"))?;
            writer
                .start_file(&rel, opts)
                .map_err(|e| format!("start jar entry {rel}: {e}"))?;
            writer
                .write_all(&data)
                .map_err(|e| format!("write jar entry {rel}: {e}"))?;
        }
    }
    Ok(())
}
