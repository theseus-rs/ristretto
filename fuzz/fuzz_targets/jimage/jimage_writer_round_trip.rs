#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_jimage::{is_tree_info_resource, Compression, Endian, Image, ImageWriter};

const MAX_INPUT_LEN: usize = 4096;
const MAX_ENTRIES: usize = 16;

fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > MAX_INPUT_LEN {
        return;
    }

    let flags = data[0];
    let endian = if (flags & 1) == 0 {
        Endian::Little
    } else {
        Endian::Big
    };
    let compression = if (flags & 2) == 0 {
        Compression::None
    } else {
        Compression::Zip(1)
    };
    let include_tree = (flags & 4) != 0;

    let mut writer = ImageWriter::new()
        .endian(endian)
        .compression(compression)
        .include_tree_resources(include_tree);

    let mut rest = &data[1..];
    let mut added = 0usize;
    while added < MAX_ENTRIES && rest.len() >= 2 {
        let path_len = usize::from(rest[0]);
        let payload_len = usize::from(rest[1]);
        rest = &rest[2..];
        if rest.len() < path_len {
            break;
        }
        let (path_bytes, tail) = rest.split_at(path_len);
        let take_payload = payload_len.min(tail.len());
        let (payload, next) = tail.split_at(take_payload);
        rest = next;

        let Ok(path) = std::str::from_utf8(path_bytes) else {
            continue;
        };
        if include_tree && is_tree_info_resource(path) {
            continue;
        }
        if writer.add_resource(path, payload.to_vec()).is_ok() {
            added += 1;
        }
    }

    if let Ok(bytes) = writer.to_bytes() {
        if let Ok(image) = Image::from_bytes(bytes) {
            let _ = image.info();
            let _ = image.entry_names();
            for resource in image.iter().take(64) {
                let _ = resource;
            }
        }
    }
});
