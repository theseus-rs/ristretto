//! Downloads, SHA-256 verifies, compiles, and caches JPC + `FreeDOS` 1.4 + Shareware DOOM v1.9
//! into `~/.ristretto/jpc/`.

use crate::fat16::{DosTree, build_fat16_disk_image, build_fat16_disk_image_with_label};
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

const FREEDOS14_ARCHIVE_URL: &str = "https://www.ibiblio.org/pub/micro/pc-stuff/freedos/files/distributions/1.4/FD14-FloppyEdition.zip";
const FREEDOS14_ARCHIVE_SHA256: &str =
    "45b1fa7c52dd996c3bfa5e352ffcd410781b952a6ad629f15a4c9ec4bbaefc5a";
const FREEDOS14_FLOPPY_ENTRY: &str = "144m/x86BOOT.img";

const DOOM_ARCHIVE_URL: &str = "https://archive.org/download/doom_20230531/doom_dos.ZIP";
const DOOM_ARCHIVE_SHA256: &str =
    "9ed3172e728d403962f874eaba93b4b973af1e57a8608bd803fc6e02d137fbc6";

const LAUNCHER_JAVA: &str = include_str!("../java/org/ristretto/jpc/RistrettoJpcLauncher.java");
const JPC_AUDIO_PATCH_VERSION: &str = "audio-v1";

const DOOM_BAT: &[u8] = b"@echo off\r\nset BLASTER=A220 I7 D1 H5 T6\r\nc:\r\ncd \\doom\r\ndoom\r\n";

fn replace_once(src: &str, needle: &str, replacement: &str, label: &str) -> Result<String, String> {
    if !src.contains(needle) {
        return Err(format!("expected pattern not found while patching {label}"));
    }
    Ok(src.replacen(needle, replacement, 1))
}

/// Applies targeted audio reliability fixes to upstream JPC peripheral sources before `javac`:
/// - `AudioLayer.java`: daemon audio thread, 1024-byte chunks with 4 ms underrun sleep, and
///   null-safe `stop()` that closes the `SourceDataLine` without deadlocking on `drain()`.
/// - `Midi.java`: honor `-midi-device none` so Gervill `SoftSynthesizer` is not opened when only
///   `AdLib` OPL3 / Sound Blaster PCM is used.
/// - `Mixer.java`: strip leftover `System.out.printf` debug spam from the 8-bit PCM mixer path.
/// - `SBlaster.java`: advance and wrap `DMAChannel.currentWordCount` across DMA reads (upstream
///   always read from offset 0, breaking Sound Blaster SFX ring buffers).
#[expect(clippy::too_many_lines)]
pub(crate) fn patch_jpc_audio_source(src_rel: &str, raw: Vec<u8>) -> Result<Vec<u8>, String> {
    match src_rel {
        "org/jpc/emulator/peripheral/AudioLayer.java" => {
            let src = String::from_utf8(raw).map_err(|e| format!("AudioLayer.java utf8: {e}"))?;
            let src = replace_once(
                &src,
                "            audioThread = new Thread() {",
                "            audioThread = new Thread(\"JPC Audio\") {",
                "AudioLayer.java thread",
            )?;
            let src = replace_once(
                &src,
                "                            try {Thread.sleep(20);} catch (Exception e){}",
                "                            try {Thread.sleep(4);} catch (Exception e){}",
                "AudioLayer.java sleep",
            )?;
            let src = replace_once(
                &src,
                "            audioBuffer = new byte[512]; // this needs to be smaller than buffer size passed into open other line.write will block\r\n            audioThread.start();",
                "            audioBuffer = new byte[1024];\r\n            audioThread.setDaemon(true);\r\n            audioThread.start();",
                "AudioLayer.java buffer",
            )?;
            let src = replace_once(
                &src,
                "    public static void stop() {\r\n        audioThreadExit = true;\r\n        try {audioThread.join(2000);} catch (Exception e){}\r\n        line.drain();\r\n        line.stop();\r\n    }",
                "    public static void stop() {\r\n        audioThreadExit = true;\r\n        Thread t = audioThread;\r\n        audioThread = null;\r\n        if (t != null) {\r\n            t.interrupt();\r\n            try {t.join(2000);} catch (Exception e){}\r\n        }\r\n        SourceDataLine l = line;\r\n        line = null;\r\n        if (l != null) {\r\n            try {l.stop();} catch (Exception e){}\r\n            try {l.close();} catch (Exception e){}\r\n        }\r\n    }",
                "AudioLayer.java stop",
            )?;
            Ok(src.into_bytes())
        }
        "org/jpc/emulator/peripheral/Midi.java" => {
            let src = String::from_utf8(raw).map_err(|e| format!("Midi.java utf8: {e}"))?;
            let src = replace_once(
                &src,
                "String dev = Option.mididevice.value(\"default\");",
                "String dev = Option.mididevice.value(\"default\");\r\n        if (dev.equalsIgnoreCase(\"none\")) return;",
                "Midi.java mididevice none",
            )?;
            Ok(src.into_bytes())
        }
        "org/jpc/emulator/peripheral/Mixer.java" => {
            let src = String::from_utf8(raw).map_err(|e| format!("Mixer.java utf8: {e}"))?;
            let src = replace_once(
                &src,
                "                if (mixpos < 10)\r\n                {\r\n                    System.out.printf(\"last[0]=%d diff[0]=%d diff_mull=%d \\n\",last[0], diff[0], diff_mul);\r\n                System.out.printf(\"mixpos=%d 0=%d sample=%d volmul=%d\\n\", mixpos, mixer.work[mixpos][0], sample, volmul[0]);\r\n                }\r\n",
                "",
                "Mixer.java debug printf",
            )?;
            Ok(src.into_bytes())
        }
        "org/jpc/emulator/peripheral/SBlaster.java" => {
            let src = String::from_utf8(raw).map_err(|e| format!("SBlaster.java utf8: {e}"))?;
            let helper = concat!(
                "    private static int readDmaBytes(byte[] dst, int dstOff, int byteLen, boolean is16Bit) {\r\n",
                "        DMAController.DMAChannel ch = sb.dma.chan;\r\n",
                "        if (ch == null || byteLen <= 0) return 0;\r\n",
                "        int shift = is16Bit ? 1 : 0;\r\n",
                "        int dmaLen = (ch.baseWordCount + 1) << shift;\r\n",
                "        if (dmaLen <= 0) return 0;\r\n",
                "        int maxCopy = Math.min(byteLen, dst.length - dstOff);\r\n",
                "        int copied = 0;\r\n",
                "        while (copied < maxCopy) {\r\n",
                "            int avail = dmaLen - ch.currentWordCount;\r\n",
                "            if (avail <= 0) {\r\n",
                "                if ((ch.mode & 0x10) != 0) {\r\n",
                "                    ch.currentWordCount = 0;\r\n",
                "                    avail = dmaLen;\r\n",
                "                } else {\r\n",
                "                    break;\r\n",
                "                }\r\n",
                "            }\r\n",
                "            int chunk = Math.min(maxCopy - copied, avail);\r\n",
                "            ch.readMemory(dst, dstOff + copied, ch.currentWordCount, chunk);\r\n",
                "            ch.currentWordCount += chunk;\r\n",
                "            if (ch.currentWordCount >= dmaLen && (ch.mode & 0x10) != 0) {\r\n",
                "                ch.currentWordCount = 0;\r\n",
                "            }\r\n",
                "            copied += chunk;\r\n",
                "        }\r\n",
                "        return copied;\r\n",
                "    }\r\n\r\n",
                "    private static void GenerateDMASound(/*Bitu*/int size) {\r\n",
                "        if (size > DMA_BUFSIZE - sb.dma.remain_size) size = DMA_BUFSIZE - sb.dma.remain_size;",
            );
            let src = replace_once(
                &src,
                "    private static void GenerateDMASound(/*Bitu*/int size) {",
                helper,
                "SBlaster.java readDmaBytes",
            )?;
            let src = src
                .replace(
                    "sb.dma.chan.readMemory(sb.dma.buf.b8, 0, sb.dma.position, size);",
                    "readDmaBytes(sb.dma.buf.b8, 0, size, false);",
                )
                .replace(
                    "sb.dma.chan.readMemory(sb.dma.buf.b8, sb.dma.remain_size, sb.dma.position, size);",
                    "readDmaBytes(sb.dma.buf.b8, sb.dma.remain_size, size, false);",
                )
                .replace(
                    "sb.dma.chan.readMemory(sb.dma.buf.b16tmp, sb.dma.remain_size, sb.dma.position, 2*size);",
                    "readDmaBytes(sb.dma.buf.b16tmp, sb.dma.remain_size, 2*size, sb.dma.mode == DSP_DMA_16);",
                )
                .replace(
                    "sb.dma.chan.readMemory(sb.dma.buf.b16tmp, 0, sb.dma.position, 2*size);",
                    "readDmaBytes(sb.dma.buf.b16tmp, 0, 2*size, sb.dma.mode == DSP_DMA_16);",
                )
                .replace(
                    "sb.dma.chan.readMemory(sb.dma.buf.b8, 0, sb.dma.position, val);",
                    "readDmaBytes(sb.dma.buf.b8, 0, val, false);",
                );
            if src.contains("sb.dma.chan.readMemory(") {
                return Err(
                    "unpatched sb.dma.chan.readMemory call remains in SBlaster.java".into(),
                );
            }
            Ok(src.into_bytes())
        }
        _ => Ok(raw),
    }
}

const FREEDOS14_CONFIG_SYS: &[u8] = concat!(
    "!COUNTRY=001,858:\\FREEDOS\\BIN\\COUNTRY.SYS\r\n",
    "!LASTDRIVE=Z\r\n",
    "!BUFFERS=20\r\n",
    "!FILES=40\r\n",
    "SHELL=\\FREEDOS\\BIN\\COMMAND.COM \\FREEDOS\\BIN /E:2048 /P=\\FDAUTO.BAT\r\n",
)
.as_bytes();

const FREEDOS14_README_TXT: &[u8] = concat!(
    "FreeDOS 1.4 running inside the JPC x86 emulator on Ristretto.\r\n",
    "\r\n",
    "This clean 16 MiB FAT16 hard disk (C:) is ready for your DOS files.\r\n",
    "FreeDOS 1.4 system utilities live on A:\\FREEDOS\\BIN (already in PATH).\r\n",
    "Try commands such as VER, MEM, DIR A:\\FREEDOS\\BIN, or FDISK.\r\n",
)
.as_bytes();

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

fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, String> {
    let bytes: [u8; 2] = buf
        .get(off..off + 2)
        .ok_or_else(|| format!("unexpected EOF reading u16 at offset {off}"))?
        .try_into()
        .map_err(|_| "u16 slice conversion failed".to_string())?;
    Ok(u16::from_le_bytes(bytes))
}

/// Patches the official `FreeDOS` 1.4 Floppy Edition `x86BOOT.img` (FAT12) in-place so it boots
/// straight to the `A:\>` interactive prompt without pausing at the language selection menu or
/// launching the OS installer (`SETUP.BAT`).
pub(crate) fn prepare_freedos14_boot_floppy(raw: &mut [u8]) -> Result<(), String> {
    if raw.len() < 512 {
        return Err("FreeDOS 1.4 floppy image is smaller than one sector".to_string());
    }
    let bps = usize::from(read_u16_le(raw, 11)?);
    let spc = usize::from(*raw.get(13).ok_or("missing sectors-per-cluster")?);
    let rsvd = usize::from(read_u16_le(raw, 14)?);
    let nfats = usize::from(*raw.get(16).ok_or("missing FAT count")?);
    let nroot = usize::from(read_u16_le(raw, 17)?);
    let spf = usize::from(read_u16_le(raw, 22)?);
    if bps == 0 || spc == 0 || nfats == 0 || nroot == 0 || spf == 0 {
        return Err("invalid FAT12 BPB in FreeDOS 1.4 floppy image".to_string());
    }
    let root_off = (rsvd + nfats * spf) * bps;
    let data_off = root_off + nroot * 32;
    let bpc = spc * bps;
    if data_off > raw.len() {
        return Err("FreeDOS 1.4 FAT12 root directory exceeds image bounds".to_string());
    }
    if FREEDOS14_CONFIG_SYS.len() > bpc {
        return Err("replacement FDCONFIG.SYS exceeds FAT12 cluster size".to_string());
    }

    let mut patched_config = false;
    let mut removed_setup = false;
    let mut off = root_off;
    while off + 32 <= data_off {
        let name = raw
            .get(off..off + 11)
            .ok_or("root directory entry out of bounds")?;
        if name.first() == Some(&0) {
            break;
        }
        if name == b"FDCONFIGSYS" {
            let clus = usize::from(read_u16_le(raw, off + 26)?);
            if clus < 2 {
                return Err("invalid starting cluster for FDCONFIG.SYS".to_string());
            }
            let file_off = data_off + (clus - 2) * bpc;
            let cluster = raw
                .get_mut(file_off..file_off + bpc)
                .ok_or("FDCONFIG.SYS cluster out of bounds")?;
            cluster.fill(0);
            if let Some(dst) = cluster.get_mut(..FREEDOS14_CONFIG_SYS.len()) {
                dst.copy_from_slice(FREEDOS14_CONFIG_SYS);
            }
            let new_size = u32::try_from(FREEDOS14_CONFIG_SYS.len())
                .map_err(|_| "FDCONFIG.SYS length overflow".to_string())?;
            if let Some(size_slot) = raw.get_mut(off + 28..off + 32) {
                size_slot.copy_from_slice(&new_size.to_le_bytes());
            }
            patched_config = true;
        } else if name == b"SETUP   BAT" {
            if let Some(first) = raw.get_mut(off) {
                *first = 0xE5;
            }
            removed_setup = true;
        }
        off += 32;
    }

    if !patched_config {
        return Err("FDCONFIG.SYS not found in FreeDOS 1.4 boot floppy".to_string());
    }
    if !removed_setup {
        return Err("SETUP.BAT not found in FreeDOS 1.4 boot floppy".to_string());
    }
    Ok(())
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

/// Ensures the compiled `jpc-doom-<hash>.jar` (containing JPC, `RistrettoJpcLauncher`, Bochs
/// BIOS, modern `FreeDOS` 1.4 without games, and a clean Shareware DOOM v1.9 disk image) exists
/// in `~/.ristretto/jpc/` and returns its path.
#[expect(clippy::too_many_lines, clippy::print_stderr)]
pub(crate) async fn ensure_jpc_jar(java_home: &Path) -> Result<PathBuf, String> {
    let dir = cache_dir()?;
    let mut key_hasher = Sha256::new();
    key_hasher.update(LAUNCHER_JAVA.as_bytes());
    key_hasher.update(FREEDOS14_ARCHIVE_SHA256.as_bytes());
    key_hasher.update(FREEDOS14_CONFIG_SYS);
    key_hasher.update(JPC_ARCHIVE_SHA256.as_bytes());
    key_hasher.update(DOOM_ARCHIVE_SHA256.as_bytes());
    key_hasher.update(JPC_AUDIO_PATCH_VERSION.as_bytes());
    key_hasher.update(DOOM_BAT);
    let key_digest = key_hasher.finalize();
    let mut bundle_hash = String::with_capacity(12);
    for byte in key_digest.iter().take(6) {
        use std::fmt::Write as _;
        let _ = write!(&mut bundle_hash, "{byte:02x}");
    }
    let jar_path = dir.join(format!("jpc-doom-{bundle_hash}.jar"));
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
    let freedos14_zip_path = fetch_verified(
        &dir,
        "FD14-FloppyEdition.zip",
        FREEDOS14_ARCHIVE_URL,
        FREEDOS14_ARCHIVE_SHA256,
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
    let work = dir.join(format!("build-doom-{}", std::process::id()));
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
            let content = patch_jpc_audio_source(src_rel, content)?;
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

    // Extract and patch official FreeDOS 1.4 Floppy Edition boot disk (no games).
    let fd14_bytes =
        fs::read(&freedos14_zip_path).map_err(|e| format!("read FreeDOS 1.4 zip: {e}"))?;
    let mut fd14_zip = ZipArchive::new(Cursor::new(fd14_bytes))
        .map_err(|e| format!("open FreeDOS 1.4 zip: {e}"))?;
    let mut freedos14_img = Vec::new();
    {
        let mut boot_entry = fd14_zip
            .by_name(FREEDOS14_FLOPPY_ENTRY)
            .map_err(|e| format!("extract {FREEDOS14_FLOPPY_ENTRY} from FreeDOS 1.4 zip: {e}"))?;
        boot_entry
            .read_to_end(&mut freedos14_img)
            .map_err(|e| format!("read {FREEDOS14_FLOPPY_ENTRY}: {e}"))?;
    }
    prepare_freedos14_boot_floppy(&mut freedos14_img)?;
    resources.push(("resources/images/freedos14.img".to_string(), freedos14_img));

    // Build a clean 16 MiB FAT16 hard-disk image (C:) for FreeDOS 1.4 without any games.
    let mut freedos_hda_tree = DosTree::new();
    freedos_hda_tree.insert(
        String::new(),
        vec![("README.TXT".to_string(), FREEDOS14_README_TXT.to_vec())],
    );
    let freedos_hda = build_fat16_disk_image(&freedos_hda_tree)?;
    resources.push(("resources/images/freedos-hda.img".to_string(), freedos_hda));

    // Add Ristretto's lightweight JPC launcher source.
    let launcher_dest = src_dir.join("org/ristretto/jpc/RistrettoJpcLauncher.java");
    if let Some(parent) = launcher_dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir launcher dir: {e}"))?;
    }
    fs::write(&launcher_dest, LAUNCHER_JAVA).map_err(|e| format!("write launcher java: {e}"))?;
    java_sources.push(launcher_dest);

    // Build a clean 16 MiB FAT16 hard-disk image containing only Shareware DOOM v1.9
    // (skipping JPC's bundled dosgames.img, which includes third-party commercial titles).
    let mut doom_tree = DosTree::new();
    doom_tree.insert(
        String::new(),
        vec![("DOOM.BAT".to_string(), DOOM_BAT.to_vec())],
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
    doom_tree.insert("DOOM".to_string(), doom_files);
    let doom_hda = build_fat16_disk_image_with_label(&doom_tree, *b"DOOM       ")?;
    resources.push(("resources/images/doom.img".to_string(), doom_hda));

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

    // Package compiled classes + BIOS + FreeDOS 1.4 + Shareware DOOM images into one JAR.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(clippy::indexing_slicing)]
    fn prepare_freedos14_boot_floppy_patches_config_and_removes_setup() {
        // Construct a minimal 1.44 MiB FAT12 layout matching x86BOOT.img BPB geometry.
        let mut img = vec![0u8; 2880 * 512];
        img[11..13].copy_from_slice(&512u16.to_le_bytes());
        img[13] = 1; // spc
        img[14..16].copy_from_slice(&1u16.to_le_bytes()); // rsvd
        img[16] = 2; // nfats
        img[17..19].copy_from_slice(&224u16.to_le_bytes()); // nroot
        img[22..24].copy_from_slice(&9u16.to_le_bytes()); // spf

        let root_off = (1 + 2 * 9) * 512;
        let data_off = root_off + 224 * 32;

        // Entry 0: FDCONFIG.SYS at cluster 5
        img[root_off..root_off + 11].copy_from_slice(b"FDCONFIGSYS");
        img[root_off + 26..root_off + 28].copy_from_slice(&5u16.to_le_bytes());
        img[root_off + 28..root_off + 32].copy_from_slice(&392u32.to_le_bytes());
        let cfg_off = data_off + (5 - 2) * 512;
        img[cfg_off..cfg_off + 16].copy_from_slice(b"MENUDEFAULT=1,10");

        // Entry 1: SETUP.BAT
        let setup_off = root_off + 32;
        img[setup_off..setup_off + 11].copy_from_slice(b"SETUP   BAT");

        prepare_freedos14_boot_floppy(&mut img).expect("patch should succeed");

        assert_eq!(img[setup_off], 0xE5);
        assert_eq!(
            &img[cfg_off..cfg_off + FREEDOS14_CONFIG_SYS.len()],
            FREEDOS14_CONFIG_SYS
        );
        let new_len = u32::from_le_bytes(img[root_off + 28..root_off + 32].try_into().unwrap());
        assert_eq!(new_len as usize, FREEDOS14_CONFIG_SYS.len());
    }

    #[test]
    fn patch_jpc_audio_source_patches_midi_and_mixer() {
        let midi =
            b"public Midi() {\r\n\t\tString dev = Option.mididevice.value(\"default\");\r\n}"
                .to_vec();
        let patched_midi = String::from_utf8(
            patch_jpc_audio_source("org/jpc/emulator/peripheral/Midi.java", midi).unwrap(),
        )
        .unwrap();
        assert!(patched_midi.contains("if (dev.equalsIgnoreCase(\"none\")) return;"));

        let mixer = b"a\r\n                if (mixpos < 10)\r\n                {\r\n                    System.out.printf(\"last[0]=%d diff[0]=%d diff_mull=%d \\n\",last[0], diff[0], diff_mul);\r\n                System.out.printf(\"mixpos=%d 0=%d sample=%d volmul=%d\\n\", mixpos, mixer.work[mixpos][0], sample, volmul[0]);\r\n                }\r\nb".to_vec();
        let patched_mixer = String::from_utf8(
            patch_jpc_audio_source("org/jpc/emulator/peripheral/Mixer.java", mixer).unwrap(),
        )
        .unwrap();
        assert!(!patched_mixer.contains("System.out.printf"));
    }
}
