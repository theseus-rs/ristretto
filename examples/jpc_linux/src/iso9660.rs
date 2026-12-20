//! Minimal pure-Rust ISO-9660 reader and El Torito ISOLINUX ISO builder.
//!
//! Used to extract `/boot/vmlinuz`, `/boot/core.gz`, and `/boot/isolinux/isolinux.bin` from the
//! official Tiny Core Linux ISO and repackage them with an uncompressed initramfs (`core.img`)
//! and instant-autoboot `isolinux.cfg` so Linux 6.12 skips emulated gzip decompression at boot.

const SECTOR_SIZE: usize = 2048;
const PVD_SECTOR: usize = 16;

fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, String> {
    let bytes: [u8; 4] = buf
        .get(off..off + 4)
        .ok_or_else(|| format!("unexpected EOF reading u32 at offset {off}"))?
        .try_into()
        .map_err(|_| "u32 slice conversion failed".to_string())?;
    Ok(u32::from_le_bytes(bytes))
}

fn normalize_iso_ident(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    let without_version = s.split(';').next().unwrap_or(&s);
    without_version.trim_end_matches('.').to_ascii_uppercase()
}

fn find_in_directory(
    iso: &[u8],
    dir_lba: usize,
    dir_size: usize,
    target_upper: &str,
) -> Result<(usize, usize, bool), String> {
    let dir_start = dir_lba
        .checked_mul(SECTOR_SIZE)
        .ok_or_else(|| "ISO directory offset overflow".to_string())?;
    let dir_end = dir_start
        .checked_add(dir_size)
        .ok_or_else(|| "ISO directory end overflow".to_string())?;
    if dir_end > iso.len() {
        return Err("ISO directory extent exceeds image bounds".to_string());
    }

    let mut pos = dir_start;
    while pos < dir_end {
        let rec_len = usize::from(*iso.get(pos).ok_or("directory record out of bounds")?);
        if rec_len == 0 {
            let next_sector = ((pos - dir_start) / SECTOR_SIZE + 1) * SECTOR_SIZE + dir_start;
            if next_sector >= dir_end {
                break;
            }
            pos = next_sector;
            continue;
        }
        if rec_len < 33 || pos + rec_len > dir_end {
            return Err(format!("invalid ISO directory record length {rec_len}"));
        }
        let ident_len = usize::from(*iso.get(pos + 32).ok_or("missing identifier length")?);
        let ident_end = pos + 33 + ident_len;
        if ident_end > pos + rec_len {
            return Err("ISO directory identifier exceeds record bounds".to_string());
        }
        let ident = iso
            .get(pos + 33..ident_end)
            .ok_or("identifier slice out of bounds")?;
        if normalize_iso_ident(ident) == target_upper {
            let lba = usize::try_from(read_u32_le(iso, pos + 2)?)
                .map_err(|_| "extent LBA overflow".to_string())?;
            let size = usize::try_from(read_u32_le(iso, pos + 10)?)
                .map_err(|_| "extent size overflow".to_string())?;
            let flags = *iso.get(pos + 25).ok_or("missing file flags")?;
            let is_dir = (flags & 0x02) != 0;
            return Ok((lba, size, is_dir));
        }
        pos += rec_len;
    }

    Err(format!("ISO entry '{target_upper}' not found"))
}

/// Extracts a file by slash-separated path (e.g. `"boot/vmlinuz"`) from an ISO-9660 image.
pub(crate) fn extract_file(iso: &[u8], path: &str) -> Result<Vec<u8>, String> {
    let pvd_off = PVD_SECTOR * SECTOR_SIZE;
    let pvd = iso
        .get(pvd_off..pvd_off + SECTOR_SIZE)
        .ok_or_else(|| "ISO image too small for Primary Volume Descriptor".to_string())?;
    if pvd.first() != Some(&1) || pvd.get(1..6) != Some(b"CD001") {
        return Err("missing ISO-9660 Primary Volume Descriptor signature".to_string());
    }

    let mut cur_lba = usize::try_from(read_u32_le(pvd, 156 + 2)?)
        .map_err(|_| "root extent LBA overflow".to_string())?;
    let mut cur_size = usize::try_from(read_u32_le(pvd, 156 + 10)?)
        .map_err(|_| "root extent size overflow".to_string())?;
    let mut cur_is_dir = true;

    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    if parts.is_empty() {
        return Err("ISO file path must not be empty".to_string());
    }

    for (idx, part) in parts.iter().enumerate() {
        if !cur_is_dir {
            return Err(format!("path component before '{part}' is not a directory"));
        }
        let target = part.to_ascii_uppercase();
        let (lba, size, is_dir) = find_in_directory(iso, cur_lba, cur_size, &target)?;
        if idx + 1 == parts.len() && is_dir {
            return Err(format!("ISO path '{path}' refers to a directory"));
        }
        cur_lba = lba;
        cur_size = size;
        cur_is_dir = is_dir;
    }

    let file_start = cur_lba
        .checked_mul(SECTOR_SIZE)
        .ok_or_else(|| "ISO file offset overflow".to_string())?;
    let file_end = file_start
        .checked_add(cur_size)
        .ok_or_else(|| "ISO file end overflow".to_string())?;
    iso.get(file_start..file_end)
        .map(<[u8]>::to_vec)
        .ok_or_else(|| format!("ISO file '{path}' extent exceeds image bounds"))
}

fn sectors_for(len: usize) -> usize {
    len.div_ceil(SECTOR_SIZE)
}

fn write_both16(dst: &mut [u8], value: u16) {
    if let Some(slot) = dst.get_mut(0..2) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
    if let Some(slot) = dst.get_mut(2..4) {
        slot.copy_from_slice(&value.to_be_bytes());
    }
}

fn write_both32(dst: &mut [u8], value: u32) {
    if let Some(slot) = dst.get_mut(0..4) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
    if let Some(slot) = dst.get_mut(4..8) {
        slot.copy_from_slice(&value.to_be_bytes());
    }
}

fn build_dir_record(name: &[u8], lba: u32, size: u32, is_dir: bool) -> Result<Vec<u8>, String> {
    let mut rec_len = 33 + name.len();
    if rec_len % 2 == 1 {
        rec_len += 1;
    }
    let rec_len_u8 = u8::try_from(rec_len).map_err(|_| "directory record too long".to_string())?;
    let name_len_u8 = u8::try_from(name.len()).map_err(|_| "identifier too long".to_string())?;
    let mut rec = vec![0u8; rec_len];
    if let Some(slot) = rec.get_mut(0) {
        *slot = rec_len_u8;
    }
    if let Some(slot) = rec.get_mut(2..10) {
        write_both32(slot, lba);
    }
    if let Some(slot) = rec.get_mut(10..18) {
        write_both32(slot, size);
    }
    if let Some(slot) = rec.get_mut(18..25) {
        slot.copy_from_slice(&[125, 9, 29, 0, 0, 0, 0]);
    }
    if let Some(slot) = rec.get_mut(25) {
        *slot = if is_dir { 0x02 } else { 0x00 };
    }
    if let Some(slot) = rec.get_mut(28..32) {
        write_both16(slot, 1);
    }
    if let Some(slot) = rec.get_mut(32) {
        *slot = name_len_u8;
    }
    if let Some(slot) = rec.get_mut(33..33 + name.len()) {
        slot.copy_from_slice(name);
    }
    Ok(rec)
}

fn build_dir_sector(
    self_lba: u32,
    parent_lba: u32,
    entries: &[(&[u8], u32, u32, bool)],
) -> Result<[u8; SECTOR_SIZE], String> {
    let sector_u32 = u32::try_from(SECTOR_SIZE).map_err(|_| "sector size overflow".to_string())?;
    let mut sector = [0u8; SECTOR_SIZE];
    let mut cursor = 0usize;
    let mut sorted = entries.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(b.0));

    let dot = build_dir_record(&[0x00], self_lba, sector_u32, true)?;
    let dotdot = build_dir_record(&[0x01], parent_lba, sector_u32, true)?;
    for rec in [dot, dotdot] {
        let next = cursor + rec.len();
        sector
            .get_mut(cursor..next)
            .ok_or("directory sector overflow")?
            .copy_from_slice(&rec);
        cursor = next;
    }
    for (name, lba, size, is_dir) in sorted {
        let rec = build_dir_record(name, lba, size, is_dir)?;
        let next = cursor + rec.len();
        sector
            .get_mut(cursor..next)
            .ok_or("directory sector overflow")?
            .copy_from_slice(&rec);
        cursor = next;
    }
    Ok(sector)
}

fn build_path_record(name: &[u8], lba: u32, parent_idx: u16, little_endian: bool) -> Vec<u8> {
    let name_len = u8::try_from(name.len()).unwrap_or(0);
    let mut rec = Vec::with_capacity(8 + name.len() + 1);
    rec.push(name_len);
    rec.push(0);
    if little_endian {
        rec.extend_from_slice(&lba.to_le_bytes());
        rec.extend_from_slice(&parent_idx.to_le_bytes());
    } else {
        rec.extend_from_slice(&lba.to_be_bytes());
        rec.extend_from_slice(&parent_idx.to_be_bytes());
    }
    rec.extend_from_slice(name);
    if name.len() % 2 == 1 {
        rec.push(0);
    }
    rec
}

fn append_padded_sector(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(data);
    let rem = data.len() % SECTOR_SIZE;
    if rem != 0 {
        out.resize(out.len() + (SECTOR_SIZE - rem), 0);
    }
}

/// Builds a bootable El Torito ISO-9660 image containing ISOLINUX, `/boot/vmlinuz`, and an
/// uncompressed initramfs `/boot/core.img`.
#[expect(clippy::too_many_lines)]
pub(crate) fn build_tinycore_iso(
    isolinux_bin_raw: &[u8],
    isolinux_cfg: &[u8],
    vmlinuz: &[u8],
    core_img: &[u8],
) -> Result<Vec<u8>, String> {
    if isolinux_bin_raw.len() < 64 {
        return Err("isolinux.bin is smaller than 64 bytes".to_string());
    }

    let lba_boot_cat: u32 = 24;
    let lba_isolinux_bin: u32 = lba_boot_cat + 1;
    let lba_isolinux_cfg: u32 = lba_isolinux_bin
        + u32::try_from(sectors_for(isolinux_bin_raw.len()))
            .map_err(|_| "isolinux.bin sector overflow".to_string())?;
    let lba_vmlinuz: u32 = lba_isolinux_cfg
        + u32::try_from(sectors_for(isolinux_cfg.len()))
            .map_err(|_| "isolinux.cfg sector overflow".to_string())?;
    let lba_core_img: u32 = lba_vmlinuz
        + u32::try_from(sectors_for(vmlinuz.len()))
            .map_err(|_| "vmlinuz sector overflow".to_string())?;
    let total_sectors: u32 = lba_core_img
        + u32::try_from(sectors_for(core_img.len()))
            .map_err(|_| "core.img sector overflow".to_string())?;

    let isolinux_len_u32 =
        u32::try_from(isolinux_bin_raw.len()).map_err(|_| "isolinux.bin too large".to_string())?;
    let isolinux_cfg_len_u32 =
        u32::try_from(isolinux_cfg.len()).map_err(|_| "isolinux.cfg too large".to_string())?;
    let vmlinuz_len_u32 =
        u32::try_from(vmlinuz.len()).map_err(|_| "vmlinuz too large".to_string())?;
    let core_img_len_u32 =
        u32::try_from(core_img.len()).map_err(|_| "core.img too large".to_string())?;
    let sector_u32 = u32::try_from(SECTOR_SIZE).map_err(|_| "sector size overflow".to_string())?;

    // Patch ISOLINUX boot-info-table at offset 8..64 of isolinux.bin.
    let mut isolinux_bin = isolinux_bin_raw.to_vec();
    let mut csum: u32 = 0;
    let mut off = 64usize;
    while off < isolinux_bin.len() {
        let mut word = [0u8; 4];
        let take = (isolinux_bin.len() - off).min(4);
        if let (Some(dst), Some(src)) = (word.get_mut(..take), isolinux_bin.get(off..off + take)) {
            dst.copy_from_slice(src);
        }
        csum = csum.wrapping_add(u32::from_le_bytes(word));
        off += 4;
    }
    let pvd_lba_u32 = u32::try_from(PVD_SECTOR).map_err(|_| "PVD LBA overflow".to_string())?;
    if let Some(slot) = isolinux_bin.get_mut(8..12) {
        slot.copy_from_slice(&pvd_lba_u32.to_le_bytes());
    }
    if let Some(slot) = isolinux_bin.get_mut(12..16) {
        slot.copy_from_slice(&lba_isolinux_bin.to_le_bytes());
    }
    if let Some(slot) = isolinux_bin.get_mut(16..20) {
        slot.copy_from_slice(&isolinux_len_u32.to_le_bytes());
    }
    if let Some(slot) = isolinux_bin.get_mut(20..24) {
        slot.copy_from_slice(&csum.to_le_bytes());
    }
    if let Some(slot) = isolinux_bin.get_mut(24..64) {
        slot.fill(0);
    }

    // Build El Torito Boot Catalog (sector 24).
    let mut boot_cat = [0u8; SECTOR_SIZE];
    boot_cat[0] = 0x01;
    boot_cat[4..12].copy_from_slice(b"TINYCORE");
    boot_cat[30] = 0x55;
    boot_cat[31] = 0xAA;
    let mut sum_words: u16 = 0;
    for &pair in boot_cat[0..32].as_chunks::<2>().0 {
        sum_words = sum_words.wrapping_add(u16::from_le_bytes(pair));
    }
    let header_checksum = 0u16.wrapping_sub(sum_words);
    boot_cat[28..30].copy_from_slice(&header_checksum.to_le_bytes());
    boot_cat[32] = 0x88; // Bootable
    boot_cat[38..40].copy_from_slice(&4u16.to_le_bytes()); // 4 * 512 = 2048 bytes
    boot_cat[40..44].copy_from_slice(&lba_isolinux_bin.to_le_bytes());

    // Directory sectors: 21 = /, 22 = /BOOT, 23 = /BOOT/ISOLINUX
    let root_dir = build_dir_sector(21, 21, &[(b"BOOT", 22, sector_u32, true)])?;
    let boot_dir = build_dir_sector(
        22,
        21,
        &[
            (b"CORE.IMG;1", lba_core_img, core_img_len_u32, false),
            (b"ISOLINUX", 23, sector_u32, true),
            (b"VMLINUZ.;1", lba_vmlinuz, vmlinuz_len_u32, false),
        ],
    )?;
    let isolinux_dir = build_dir_sector(
        23,
        22,
        &[
            (b"BOOT.CAT;1", lba_boot_cat, sector_u32, false),
            (b"ISOLINUX.BIN;1", lba_isolinux_bin, isolinux_len_u32, false),
            (
                b"ISOLINUX.CFG;1",
                lba_isolinux_cfg,
                isolinux_cfg_len_u32,
                false,
            ),
        ],
    )?;

    // L-Path Table (sector 19) and M-Path Table (sector 20)
    let mut l_pt = Vec::new();
    l_pt.extend_from_slice(&build_path_record(&[0x00], 21, 1, true));
    l_pt.extend_from_slice(&build_path_record(b"BOOT", 22, 1, true));
    l_pt.extend_from_slice(&build_path_record(b"ISOLINUX", 23, 2, true));

    let mut m_pt = Vec::new();
    m_pt.extend_from_slice(&build_path_record(&[0x00], 21, 1, false));
    m_pt.extend_from_slice(&build_path_record(b"BOOT", 22, 1, false));
    m_pt.extend_from_slice(&build_path_record(b"ISOLINUX", 23, 2, false));

    // Primary Volume Descriptor (sector 16)
    let mut pvd = [0u8; SECTOR_SIZE];
    pvd[0] = 1;
    pvd[1..6].copy_from_slice(b"CD001");
    pvd[6] = 1;
    pvd[8..40].fill(b' ');
    pvd[8..13].copy_from_slice(b"LINUX");
    pvd[40..72].fill(b' ');
    pvd[40..48].copy_from_slice(b"TINYCORE");
    write_both32(&mut pvd[80..88], total_sectors);
    write_both16(&mut pvd[120..124], 1);
    write_both16(&mut pvd[124..128], 1);
    write_both16(&mut pvd[128..132], 2048);
    let pt_len = u32::try_from(l_pt.len()).map_err(|_| "path table length overflow".to_string())?;
    write_both32(&mut pvd[132..140], pt_len);
    pvd[140..144].copy_from_slice(&19u32.to_le_bytes());
    pvd[148..152].copy_from_slice(&20u32.to_be_bytes());
    let root_rec = build_dir_record(&[0x00], 21, sector_u32, true)?;
    pvd.get_mut(156..156 + root_rec.len())
        .ok_or("PVD root record out of bounds")?
        .copy_from_slice(&root_rec);
    pvd[881] = 1;

    // El Torito Boot Record Volume Descriptor (sector 17)
    let mut boot_rec = [0u8; SECTOR_SIZE];
    boot_rec[0] = 0;
    boot_rec[1..6].copy_from_slice(b"CD001");
    boot_rec[6] = 1;
    boot_rec[7..30].copy_from_slice(b"EL TORITO SPECIFICATION");
    boot_rec[71..75].copy_from_slice(&lba_boot_cat.to_le_bytes());

    // Volume Descriptor Set Terminator (sector 18)
    let mut term = [0u8; SECTOR_SIZE];
    term[0] = 255;
    term[1..6].copy_from_slice(b"CD001");
    term[6] = 1;

    let total_bytes = usize::try_from(total_sectors)
        .map_err(|_| "ISO sector count overflow".to_string())?
        .checked_mul(SECTOR_SIZE)
        .ok_or_else(|| "ISO byte length overflow".to_string())?;
    let mut out = Vec::with_capacity(total_bytes);
    out.resize(PVD_SECTOR * SECTOR_SIZE, 0);
    out.extend_from_slice(&pvd);
    out.extend_from_slice(&boot_rec);
    out.extend_from_slice(&term);
    append_padded_sector(&mut out, &l_pt);
    append_padded_sector(&mut out, &m_pt);
    out.extend_from_slice(&root_dir);
    out.extend_from_slice(&boot_dir);
    out.extend_from_slice(&isolinux_dir);
    out.extend_from_slice(&boot_cat);
    append_padded_sector(&mut out, &isolinux_bin);
    append_padded_sector(&mut out, isolinux_cfg);
    append_padded_sector(&mut out, vmlinuz);
    append_padded_sector(&mut out, core_img);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(clippy::indexing_slicing)]
    fn build_and_extract_tinycore_iso_roundtrip() {
        let mut fake_isolinux = vec![0x90u8; 128];
        fake_isolinux[64..68].copy_from_slice(&0x1122_3344u32.to_le_bytes());
        let cfg = b"default microcore\nprompt 0\n";
        let kernel = b"FAKE_LINUX_KERNEL_IMAGE";
        let initrd = b"070701FAKE_CPIO_INITRAMFS";

        let iso = build_tinycore_iso(&fake_isolinux, cfg, kernel, initrd).expect("build ISO");
        assert_eq!(iso.len() % SECTOR_SIZE, 0);

        assert_eq!(extract_file(&iso, "boot/vmlinuz").unwrap(), kernel);
        assert_eq!(extract_file(&iso, "boot/core.img").unwrap(), initrd);
        assert_eq!(
            extract_file(&iso, "boot/isolinux/isolinux.cfg").unwrap(),
            cfg
        );

        let extracted_bin = extract_file(&iso, "boot/isolinux/isolinux.bin").unwrap();
        assert_eq!(extracted_bin.len(), fake_isolinux.len());
        // Boot-info-table PVD LBA should be patched to 16.
        assert_eq!(
            u32::from_le_bytes(extracted_bin[8..12].try_into().unwrap()),
            16
        );
        // Boot-info-table file length should match isolinux.bin length.
        assert_eq!(
            u32::from_le_bytes(extracted_bin[16..20].try_into().unwrap()),
            128
        );

        // El Torito validation entry 16-bit checksum must sum to 0.
        let boot_cat = extract_file(&iso, "boot/isolinux/boot.cat").unwrap();
        let sum: u16 = boot_cat[0..32]
            .as_chunks::<2>()
            .0
            .iter()
            .fold(0u16, |acc, &pair| {
                acc.wrapping_add(u16::from_le_bytes(pair))
            });
        assert_eq!(sum, 0);
    }
}
