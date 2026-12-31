//! Repacks a Java `lib/modules` (`JImage`) file into Big-Endian or Little-Endian format.
//!
//! Usage:
//! ```text
//! cargo run --release -p ristretto_jimage --example repack_endian -- <in> <out> [big|little]
//! ```

#![forbid(unsafe_code)]

use ristretto_jimage::{Compression, Endian, Image, ImageWriter, is_tree_info_resource};
use std::env;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::process::ExitCode;

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() < 2 || args.len() > 3 {
        let _ = writeln!(
            io::stderr(),
            "Usage: repack_endian <input_modules> <output_modules> [big|little]"
        );
        return Err("invalid arguments".into());
    }
    let (Some(in_arg), Some(out_arg)) = (args.first(), args.get(1)) else {
        return Err("invalid arguments".into());
    };
    let input = Path::new(in_arg);
    let output = Path::new(out_arg);
    let target_endian = match args.get(2).map_or("big", String::as_str) {
        "big" | "be" => Endian::Big,
        "little" | "le" => Endian::Little,
        other => {
            return Err(format!("unknown endian '{other}' (expected 'big' or 'little')").into());
        }
    };

    let image = Image::from_file(input)?;
    let src_endian = image.endian();
    if src_endian == target_endian {
        let same_file = match (std::fs::canonicalize(input), std::fs::canonicalize(output)) {
            (Ok(in_canon), Ok(out_canon)) => in_canon == out_canon,
            _ => input == output,
        };
        if !same_file {
            if let Some(parent) = output.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(input, output)?;
        }
        let action = if same_file {
            "left in place at"
        } else {
            "copied to"
        };
        let _ = writeln!(
            io::stderr(),
            "[repack_endian] {} is already {target_endian:?}; {action} {}",
            input.display(),
            output.display()
        );
        return Ok(());
    }

    let mut writer = ImageWriter::new()
        .endian(target_endian)
        .compression(Compression::None);
    let mut count = 0usize;
    for entry in &image {
        let resource = entry?;
        let full_name = resource.full_name();
        if is_tree_info_resource(&full_name) {
            continue;
        }
        writer.add_resource(&full_name, resource.data().to_vec())?;
        count += 1;
    }
    drop(image);

    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let out_file = File::create(output)?;
    let mut out_writer = BufWriter::new(out_file);
    writer.write_to(&mut out_writer)?;
    out_writer.flush()?;
    let _ = writeln!(
        io::stderr(),
        "[repack_endian] repacked {count} resources ({src_endian:?} -> {target_endian:?}) to {}",
        output.display()
    );
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let _ = writeln!(io::stderr(), "Error: {err}");
            ExitCode::FAILURE
        }
    }
}
