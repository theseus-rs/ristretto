//! Zero-dependency MBR + FAT16 hard-disk image builder for DOS software.

use std::collections::BTreeMap;

const SECTOR_SIZE: usize = 512;
const CYLINDERS: u32 = 32;
const HEADS: u32 = 16;
const SECTORS_PER_TRACK: u32 = 63;
const PART_LBA: u32 = SECTORS_PER_TRACK;

/// DOS directory tree: directory name (`""` for root, `"DOOM"`, etc.) mapped to
/// `(8.3 uppercase filename, raw file bytes)` entries.
pub(crate) type DosTree = BTreeMap<String, Vec<(String, Vec<u8>)>>;

/// Builds a 16 MiB MBR-partitioned FAT16 hard-disk image containing every file and
/// first-level directory in `tree` with the default `"FREEDOS    "` volume label.
pub(crate) fn build_fat16_disk_image(tree: &DosTree) -> Result<Vec<u8>, String> {
    build_fat16_disk_image_with_label(tree, *b"FREEDOS    ")
}

/// Builds a 16 MiB MBR-partitioned FAT16 hard-disk image containing every file and
/// first-level directory in `tree` with the given 11-byte uppercase ASCII volume label.
#[expect(clippy::too_many_lines, clippy::indexing_slicing)]
pub(crate) fn build_fat16_disk_image_with_label(
    tree: &DosTree,
    label: [u8; 11],
) -> Result<Vec<u8>, String> {
    let total_sectors = CYLINDERS * HEADS * SECTORS_PER_TRACK;
    let part_sectors = total_sectors - PART_LBA;
    let total_bytes = usize::try_from(total_sectors)
        .map_err(|_| "image size overflow".to_string())?
        * SECTOR_SIZE;
    let mut img = vec![0u8; total_bytes];

    // Write MBR partition entry 0 (type 0x04 = FAT16 < 32 MiB).
    let (sh, ss, sc) = lba_to_chs(PART_LBA);
    let (eh, es, ec) = lba_to_chs(total_sectors - 1);
    img[446] = 0x80;
    img[447] = sh;
    img[448] = ss;
    img[449] = sc;
    img[450] = 0x04;
    img[451] = eh;
    img[452] = es;
    img[453] = ec;
    img[454..458].copy_from_slice(&PART_LBA.to_le_bytes());
    img[458..462].copy_from_slice(&part_sectors.to_le_bytes());
    img[510] = 0x55;
    img[511] = 0xAA;

    // FAT16 VBR at PART_LBA (4 sectors/cluster = 2 KiB clusters, ~8,024 clusters -> true FAT16).
    let p = usize::try_from(PART_LBA).map_err(|_| "LBA overflow")? * SECTOR_SIZE;
    let spc: u8 = 4;
    let rsvd: u16 = 1;
    let nfats: u8 = 2;
    let nroot: u16 = 512;
    let spf: u16 = 32;
    let part_sectors_u16 =
        u16::try_from(part_sectors).map_err(|_| "partition sector count overflow")?;

    img[p..p + 3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
    img[p + 3..p + 11].copy_from_slice(b"MSDOS5.0");
    write_u16_le(&mut img, p + 11, 512);
    img[p + 13] = spc;
    write_u16_le(&mut img, p + 14, rsvd);
    img[p + 16] = nfats;
    write_u16_le(&mut img, p + 17, nroot);
    write_u16_le(&mut img, p + 19, part_sectors_u16);
    img[p + 21] = 0xF8;
    write_u16_le(&mut img, p + 22, spf);
    write_u16_le(
        &mut img,
        p + 24,
        u16::try_from(SECTORS_PER_TRACK).map_err(|_| "spt overflow")?,
    );
    write_u16_le(
        &mut img,
        p + 26,
        u16::try_from(HEADS).map_err(|_| "heads overflow")?,
    );
    write_u32_le(&mut img, p + 28, PART_LBA);
    write_u32_le(&mut img, p + 32, 0);
    img[p + 36] = 0x80;
    img[p + 38] = 0x29;
    write_u32_le(&mut img, p + 39, 0x0372_1917);
    img[p + 43..p + 54].copy_from_slice(&label);
    img[p + 54..p + 62].copy_from_slice(b"FAT16   ");
    img[p + 510] = 0x55;
    img[p + 511] = 0xAA;

    let fat0_off = p + usize::from(rsvd) * SECTOR_SIZE;
    let fat1_off = fat0_off + usize::from(spf) * SECTOR_SIZE;
    let root_off = fat0_off + usize::from(nfats) * usize::from(spf) * SECTOR_SIZE;
    let data_off = root_off + usize::from(nroot) * 32;
    let bpc = usize::from(spc) * SECTOR_SIZE;
    let max_clusters = (usize::from(part_sectors_u16)
        - usize::from(rsvd)
        - usize::from(nfats) * usize::from(spf)
        - usize::from(nroot) * 32 / SECTOR_SIZE)
        / usize::from(spc);

    let mut fat = vec![0u16; usize::from(spf) * 256];
    fat[0] = 0xFFF8;
    fat[1] = 0xFFFF;
    let mut next_clus: u16 = 2;

    let mut alloc_write = |data: &[u8], image: &mut [u8]| -> Result<u16, String> {
        if data.is_empty() {
            return Ok(0);
        }
        let needed = data.len().div_ceil(bpc);
        if usize::from(next_clus - 2) + needed > max_clusters {
            return Err("FAT16 disk image out of space".to_string());
        }
        let first = next_clus;
        for i in 0..needed {
            let clus = next_clus;
            next_clus = next_clus
                .checked_add(1)
                .ok_or_else(|| "FAT16 cluster overflow".to_string())?;
            fat[usize::from(clus)] = if i + 1 < needed { clus + 1 } else { 0xFFFF };
            let start = i * bpc;
            let end = (start + bpc).min(data.len());
            let pos = data_off + usize::from(clus - 2) * bpc;
            image[pos..pos + (end - start)].copy_from_slice(&data[start..end]);
        }
        Ok(first)
    };

    let mut root_entries = Vec::new();
    root_entries.extend_from_slice(&make_dirent(label, 0x08, 0, 0));

    if let Some(root_files) = tree.get("") {
        for (fname, fdata) in root_files {
            let clus = alloc_write(fdata, &mut img)?;
            let size = u32::try_from(fdata.len()).map_err(|_| "file size overflow")?;
            root_entries.extend_from_slice(&make_dirent(format_83(fname), 0x20, clus, size));
        }
    }

    for (dname, files) in tree {
        if dname.is_empty() {
            continue;
        }
        let mut dir_data = vec![0u8; 64];
        for (fname, fdata) in files {
            let clus = alloc_write(fdata, &mut img)?;
            let size = u32::try_from(fdata.len()).map_err(|_| "file size overflow")?;
            dir_data.extend_from_slice(&make_dirent(format_83(fname), 0x20, clus, size));
        }
        let dclus = alloc_write(&dir_data, &mut img)?;
        let dpos = data_off + usize::from(dclus - 2) * bpc;
        img[dpos..dpos + 32].copy_from_slice(&make_dirent(*b".          ", 0x10, dclus, 0));
        img[dpos + 32..dpos + 64].copy_from_slice(&make_dirent(*b"..         ", 0x10, 0, 0));
        root_entries.extend_from_slice(&make_dirent(format_83(dname), 0x10, dclus, 0));
    }

    if root_entries.len() > usize::from(nroot) * 32 {
        return Err("too many root directory entries for FAT16 image".to_string());
    }
    img[root_off..root_off + root_entries.len()].copy_from_slice(&root_entries);

    let mut fat_bytes = Vec::with_capacity(fat.len() * 2);
    for entry in &fat {
        fat_bytes.extend_from_slice(&entry.to_le_bytes());
    }
    img[fat0_off..fat0_off + fat_bytes.len()].copy_from_slice(&fat_bytes);
    img[fat1_off..fat1_off + fat_bytes.len()].copy_from_slice(&fat_bytes);
    Ok(img)
}

fn lba_to_chs(lba: u32) -> (u8, u8, u8) {
    let c = lba / (HEADS * SECTORS_PER_TRACK);
    let h = (lba / SECTORS_PER_TRACK) % HEADS;
    let s = (lba % SECTORS_PER_TRACK) + 1;
    let head = u8::try_from(h).unwrap_or(0);
    let sector = u8::try_from((s & 0x3F) | ((c >> 2) & 0xC0)).unwrap_or(1);
    let cyl = u8::try_from(c & 0xFF).unwrap_or(0);
    (head, sector, cyl)
}

fn format_83(name: &str) -> [u8; 11] {
    let upper = name.to_ascii_uppercase();
    let (base, ext) = upper.split_once('.').unwrap_or((upper.as_str(), ""));
    let mut out = [b' '; 11];
    for (slot, byte) in out[0..8].iter_mut().zip(base.bytes()) {
        *slot = byte;
    }
    for (slot, byte) in out[8..11].iter_mut().zip(ext.bytes()) {
        *slot = byte;
    }
    out
}

fn make_dirent(name83: [u8; 11], attr: u8, cluster: u16, size: u32) -> [u8; 32] {
    let mut entry = [0u8; 32];
    entry[0..11].copy_from_slice(&name83);
    entry[11] = attr;
    entry[22..24].copy_from_slice(&0x6000u16.to_le_bytes());
    entry[24..26].copy_from_slice(&0x4277u16.to_le_bytes());
    entry[26..28].copy_from_slice(&cluster.to_le_bytes());
    entry[28..32].copy_from_slice(&size.to_le_bytes());
    entry
}

#[expect(clippy::indexing_slicing)]
fn write_u16_le(buf: &mut [u8], off: usize, val: u16) {
    buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

#[expect(clippy::indexing_slicing)]
fn write_u32_le(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(clippy::indexing_slicing, clippy::panic_in_result_fn)]
    fn builds_valid_mbr_and_fat16_image() -> Result<(), String> {
        let mut tree = DosTree::new();
        tree.insert(
            String::new(),
            vec![("AUTORUN.BAT".to_string(), b"DIR C:\r\n".to_vec())],
        );
        tree.insert(
            "DOOM".to_string(),
            vec![
                ("DOOM.EXE".to_string(), vec![0x4D, 0x5A, 0x90, 0x00]),
                ("DOOM1.WAD".to_string(), b"IWAD".repeat(1024)),
            ],
        );
        let img = build_fat16_disk_image(&tree)?;
        assert_eq!(img.len(), 32 * 16 * 63 * 512);
        // MBR boot signature and FAT16 partition type
        assert_eq!(&img[510..512], &[0x55, 0xAA]);
        assert_eq!(img[450], 0x04);
        // FAT16 VBR signature and label
        let p = 63 * 512;
        assert_eq!(&img[p + 510..p + 512], &[0x55, 0xAA]);
        assert_eq!(&img[p + 54..p + 62], b"FAT16   ");
        // Root directory contains FREEDOS label, AUTORUN.BAT, and DOOM directory
        let root_off = p + (1 + 2 * 32) * 512;
        assert_eq!(&img[root_off..root_off + 11], b"FREEDOS    ");
        assert_eq!(&img[root_off + 32..root_off + 43], b"AUTORUN BAT");
        assert_eq!(&img[root_off + 64..root_off + 75], b"DOOM       ");
        Ok(())
    }
}
