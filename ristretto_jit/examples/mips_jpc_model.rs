//! Offline MIPS32 O32 LE (`PlayStation` 2 R5900 Emotion Engine) static cycle, dual-issue,
//! delay-slot, short-loop errata, and L1I footprint analyzer over real JPC Shareware DOOM `.class`
//! files.
//!
//! Compiles real JPC emulator methods (dispatch loop, protected-mode x86 opcodes, guest linear
//! memory/byte-array accessors, VGA renderer, SoundBlaster/OPL audio synthesis) through
//! `FastCompiler::compile_mips_code_with_inliner`, validates 100% of emitted 32-bit machine words
//! against [`is_strict_r5900_insn`], verifies 0 R5900 short-loop BTAC hazards, and projects
//! real 294.9 MHz PS2 hardware vs PCSX2 (100%–300% EE overclock) DOOM FPS.
//!
//! Usage:
//! ```text
//! cargo run --release -p ristretto_jit --example mips_jpc_model -- <extracted-jpc-classes-dir> [dump-bin-dir]
//! ```

#![forbid(unsafe_code)]

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
mod model {
    use ristretto_classfile::{ClassFile, Constant};
    use ristretto_jit::fast::{
        FastCompiler, FastFieldKind, FlatHeapAbi, InlineCalleeCallback, InlineProvider,
        ResolvedInstanceField, is_strict_r5900_insn,
    };
    use std::env;
    use std::fs;
    use std::io::{self, Write};
    use std::path::Path;

    const MODEL_HEAP: FlatHeapAbi = FlatHeapAbi {
        header_size: 16,
        mark_word_offset: 0,
        type_id_offset: 8,
        aux_offset: 12,
        block_mask: 0xFFFF,
        obj_start_bitmap_offset: 64,
        mark_bitmap_offset: 192,
        inline_cards_offset: 320,
        max_immix_object_size: 8192,
        card_shift: 9,
        card_dirty: 1,
        arena_always_contiguous: false,
        type_id_boolean_array: 1,
        type_id_byte_array: 2,
        type_id_char_array: 3,
        type_id_short_array: 4,
        type_id_int_array: 5,
        type_id_long_array: 6,
        type_id_float_array: 7,
        type_id_double_array: 8,
    };

    struct Tier2ModelProvider<'a> {
        class_file: &'a ClassFile<'a>,
    }

    impl InlineProvider for Tier2ModelProvider<'_> {
        fn is_tier2(&self) -> bool {
            true
        }

        fn with_inline_callee(
            &self,
            _: usize,
            _: u32,
            _: u16,
            _: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            false
        }

        fn resolve_instance_field(
            &self,
            _owner_ptr: usize,
            cp_index: u16,
        ) -> Option<ResolvedInstanceField> {
            let Constant::FieldRef {
                name_and_type_index,
                ..
            } = self.class_file.constant_pool.get(cp_index)?
            else {
                return None;
            };
            let (name_idx, desc_idx) = self
                .class_file
                .constant_pool
                .try_get_name_and_type(*name_and_type_index)
                .ok()?;
            let name = self.class_file.constant_pool.try_get_utf8(*name_idx).ok()?;
            let desc = self.class_file.constant_pool.try_get_utf8(*desc_idx).ok()?;
            if name.to_str_lossy() == "buffer" && desc.to_str_lossy() == "[B" {
                return Some(ResolvedInstanceField {
                    byte_offset: 24,
                    field_kind: FastFieldKind::Reference,
                    is_volatile: false,
                    is_final: false,
                    trust_final: false,
                    in_arena: true,
                    declaring_class_ptr: 0x1000,
                    owner: None,
                });
            }
            None
        }
    }

    /// Same 25 hot JPC DOOM methods used by `ppc64_jpc_model` for direct apples-to-apples comparison.
    const HOT_JPC_TARGETS: &[(&str, &str, f64)] = &[
        (
            "org/jpc/emulator/execution/codeblock/InterpretedProtectedModeBlock.class",
            "execute",
            18.0,
        ),
        (
            "org/jpc/emulator/memory/LazyCodeBlockMemory.class",
            "executeProtected",
            8.0,
        ),
        ("org/jpc/emulator/PC.class", "executeProtected", 5.0),
        (
            "org/jpc/emulator/memory/LazyCodeBlockMemory.class",
            "getDoubleWord",
            6.0,
        ),
        (
            "org/jpc/emulator/memory/LazyCodeBlockMemory.class",
            "setDoubleWord",
            5.0,
        ),
        (
            "org/jpc/emulator/memory/LazyCodeBlockMemory.class",
            "getWord",
            3.0,
        ),
        (
            "org/jpc/emulator/memory/LazyCodeBlockMemory.class",
            "setWord",
            2.0,
        ),
        (
            "org/jpc/emulator/memory/LinearAddressSpace.class",
            "getDoubleWord",
            4.0,
        ),
        (
            "org/jpc/emulator/memory/LinearAddressSpace.class",
            "setDoubleWord",
            3.0,
        ),
        (
            "org/jpc/emulator/execution/decoder/Pointer.class",
            "get32",
            5.0,
        ),
        (
            "org/jpc/emulator/execution/decoder/Pointer.class",
            "set32",
            4.0,
        ),
        (
            "org/jpc/emulator/execution/decoder/Pointer.class",
            "get8",
            3.0,
        ),
        (
            "org/jpc/emulator/execution/opcodes/pm/mov_Gd_Ed_mem.class",
            "execute",
            4.0,
        ),
        (
            "org/jpc/emulator/execution/opcodes/pm/mov_Ed_Gd_mem.class",
            "execute",
            4.0,
        ),
        (
            "org/jpc/emulator/execution/opcodes/pm/add_Gd_Ed_mem.class",
            "execute",
            3.0,
        ),
        (
            "org/jpc/emulator/execution/opcodes/pm/cmp_Gb_Eb_mem.class",
            "execute",
            2.5,
        ),
        (
            "org/jpc/emulator/execution/opcodes/pm/movzx_Gd_Eb_mem.class",
            "execute",
            3.0,
        ),
        (
            "org/jpc/emulator/execution/opcodes/pm/imul_Gd_Ed.class",
            "execute",
            2.5,
        ),
        (
            "org/jpc/emulator/execution/opcodes/pm/shl_Ed_CL.class",
            "execute",
            2.0,
        ),
        (
            "org/jpc/emulator/execution/opcodes/pm/rep_movsb_a32.class",
            "execute",
            2.0,
        ),
        (
            "org/jpc/emulator/execution/opcodes/pm/push_o32_rBXr11.class",
            "execute",
            1.5,
        ),
        (
            "org/jpc/emulator/execution/opcodes/pm/pop_o32_rBXr11.class",
            "execute",
            1.5,
        ),
        (
            "org/jpc/emulator/pci/peripheral/VGACard$DrawLine8d2.class",
            "drawLine",
            4.0,
        ),
        (
            "org/jpc/emulator/peripheral/DbOPL$Operator.class",
            "GetSample",
            2.5,
        ),
        (
            "org/jpc/emulator/peripheral/SBlaster.class",
            "ioPortRead8",
            1.5,
        ),
    ];

    #[expect(
        clippy::cast_precision_loss,
        clippy::too_many_lines,
        reason = "offline PS2 R5900 performance model prints full table and FPS projections"
    )]
    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        let args: Vec<String> = env::args().skip(1).collect();
        let Some(first_arg) = args.first() else {
            let _ = writeln!(
                io::stderr(),
                "Usage: mips_jpc_model <extracted-jpc-classes-dir> [dump-bin-dir]"
            );
            return Err("missing classes dir".into());
        };
        let classes_dir = Path::new(first_arg);
        let dump_dir = args.get(1).map(Path::new);
        if let Some(d) = dump_dir {
            fs::create_dir_all(d)?;
        }

        let mut total_insts = 0usize;
        let mut total_bytes = 0usize;
        let mut total_cycles = 0usize;
        let mut total_dual = 0usize;
        let mut total_load_stalls = 0usize;
        let mut total_filled_ds = 0usize;
        let mut total_nop_ds = 0usize;
        let mut total_syncs = 0usize;
        let mut total_ll_sc = 0usize;
        let mut total_short_loops = 0usize;
        let mut total_illegal = 0usize;
        let mut compiled_count = 0usize;
        let mut failed_count = 0usize;
        let mut weighted_cpi_num = 0.0f64;
        let mut weighted_cpi_den = 0.0f64;

        let mut out = io::stdout().lock();
        writeln!(
            out,
            "{:<54} {:>5} {:>6} {:>6} {:>5} {:>5} {:>4} {:>4} {:>4} {:>4}",
            "Method", "Insts", "Bytes", "Cyc", "Dual", "LdSt", "F-DS", "N-DS", "Sync", "LLSC"
        )?;
        writeln!(out, "{}", "-".repeat(108))?;

        for &(rel_path, method_name, weight) in HOT_JPC_TARGETS {
            let full = classes_dir.join(rel_path);
            if !full.is_file() {
                writeln!(out, "[skip] missing {rel_path}")?;
                continue;
            }
            let raw = fs::read(&full)?;
            let cf = ClassFile::from_bytes(&raw)?;
            let Some(method) = cf.methods.iter().find(|m| {
                cf.constant_pool
                    .try_get_utf8(m.name_index)
                    .is_ok_and(|n| n.to_str_lossy() == method_name)
            }) else {
                writeln!(out, "[skip] {rel_path}::{method_name} not found")?;
                continue;
            };

            let provider = Tier2ModelProvider { class_file: &cf };
            let res = FastCompiler::compile_mips_code_with_inliner(
                &cf, method, 0x1000, 0x2000, MODEL_HEAP, &provider,
            );
            match res {
                Ok((compiled, _, _, _)) => {
                    let code_prefix = compiled
                        .code
                        .get(..(compiled.code_len & !3))
                        .unwrap_or_default();
                    let (word_chunks, _) = code_prefix.as_chunks::<4>();
                    let mut illegal = 0usize;
                    for &chunk in word_chunks {
                        let w = u32::from_le_bytes(chunk);
                        if !is_strict_r5900_insn(w) {
                            illegal += 1;
                        }
                    }
                    total_illegal += illegal;

                    let s = compiled.ee_stats;
                    total_insts += s.total_insns;
                    total_bytes += s.code_bytes;
                    total_cycles += s.est_cycles;
                    total_dual += s.dual_issued_pairs;
                    total_load_stalls += s.load_use_stalls;
                    total_filled_ds += s.filled_delay_slots;
                    total_nop_ds += s.nop_delay_slots;
                    total_syncs += s.sync_insns;
                    total_ll_sc += s.ll_sc_insns;
                    total_short_loops += s.short_loop_hazards;
                    compiled_count += 1;

                    if s.total_insns > 0 {
                        let cpi = s.est_cycles as f64 / s.total_insns as f64;
                        weighted_cpi_num = f64::mul_add(weight, cpi, weighted_cpi_num);
                        weighted_cpi_den += weight;
                    }

                    let short_cls = rel_path
                        .rsplit('/')
                        .next()
                        .unwrap_or(rel_path)
                        .trim_end_matches(".class");
                    let label = format!("{short_cls}.{method_name}");
                    writeln!(
                        out,
                        "{:<54} {:>5} {:>6} {:>6} {:>5} {:>5} {:>4} {:>4} {:>4} {:>4}",
                        label,
                        s.total_insns,
                        s.code_bytes,
                        s.est_cycles,
                        s.dual_issued_pairs,
                        s.load_use_stalls,
                        s.filled_delay_slots,
                        s.nop_delay_slots,
                        s.sync_insns,
                        s.ll_sc_insns,
                    )?;

                    if let Some(d) = dump_dir {
                        let fname = format!("{short_cls}_{method_name}.bin").replace('$', "_");
                        fs::write(d.join(fname), code_prefix)?;
                    }
                }
                Err(err) => {
                    failed_count += 1;
                    writeln!(out, "[err]  {rel_path}::{method_name}: {err}")?;
                }
            }
        }

        writeln!(out, "{}", "-".repeat(108))?;
        writeln!(
            out,
            "{:<54} {:>5} {:>6} {:>6} {:>5} {:>5} {:>4} {:>4} {:>4} {:>4}",
            format!("TOTAL ({compiled_count} methods, {failed_count} failed)"),
            total_insts,
            total_bytes,
            total_cycles,
            total_dual,
            total_load_stalls,
            total_filled_ds,
            total_nop_ds,
            total_syncs,
            total_ll_sc,
        )?;

        let avg_cpi = if weighted_cpi_den > 0.0 {
            weighted_cpi_num / weighted_cpi_den
        } else {
            0.0
        };
        let ds_total = total_filled_ds + total_nop_ds;
        let ds_fill_pct = if ds_total > 0 {
            (total_filled_ds as f64 / ds_total as f64) * 100.0
        } else {
            0.0
        };
        let dual_pct = if total_insts > 0 {
            (total_dual as f64 * 2.0 / total_insts as f64) * 100.0
        } else {
            0.0
        };

        writeln!(
            out,
            "\nStrict R5900 ISA check:   {total_insts} words audited, {total_illegal} illegal (MUST be 0)"
        )?;
        writeln!(
            out,
            "R5900 short-loop check:   {total_short_loops} backward conditional branches <= 5 insns (MUST be 0)"
        )?;
        writeln!(
            out,
            "R5900 dual-issue pairing: {total_dual} pairs ({dual_pct:.1}% of instructions paired)"
        )?;
        writeln!(
            out,
            "Branch delay-slot fill:   {total_filled_ds}/{ds_total} filled ({ds_fill_pct:.1}%)"
        )?;
        writeln!(
            out,
            "Weighted R5900 CPI:       {avg_cpi:.3} cycles/inst (straight-line dual-issue model)"
        )?;
        writeln!(
            out,
            "Hot working set:          {:.1} KiB (PS2 R5900 L1I=16 KiB, L1D=8 KiB, no L2)",
            total_bytes as f64 / 1024.0
        )?;

        // Transparent first-principles FPS projection anchored to Ristretto's measured x86_64 baseline
        // (~80 MHz emulated x86 on a ~3.5 GHz OoO core; ~45 host instructions per emulated x86 op;
        // DOOM 35 FPS requires ~15-20 MHz sustained emulated 486).
        // On R5900 (no L2 cache, 16 KiB L1I / 8 KiB L1D, RDRAM miss penalty ~40-60 cycles), effective
        // CPI including L1I/L1D misses & branch mispredicts is modeled at ~2.5-3.5x straight-line CPI
        // (~140-200 EE cycles per emulated x86 op -> ~1.5-2.1 MHz at 294.9 MHz EE clock).
        let ee_mhz_100 = 294.912f64;
        let insns_per_x86_op = 65.0f64; // ~45 on x86_64 + ~45% 32-bit RISC/bounds expansion
        let effective_cpi_real_hw = avg_cpi * 2.8; // includes 16 KiB L1I / 8 KiB L1D misses (no L2)
        let effective_cpi_pcsx2 = avg_cpi * 1.35; // PCSX2 EE recompiler has host L1/L2/L3 cache
        let x86_mhz_hw = ee_mhz_100 / (insns_per_x86_op * effective_cpi_real_hw);
        let x86_mhz_pcsx2_100 = ee_mhz_100 / (insns_per_x86_op * effective_cpi_pcsx2);
        let x86_mhz_pcsx2_180 = x86_mhz_pcsx2_100 * 1.8;
        let x86_mhz_pcsx2_300 = x86_mhz_pcsx2_100 * 3.0;
        // DOOM 1.9 timedemo needs ~17 MHz sustained 486 for 35 FPS (~0.49 MHz per FPS).
        let mhz_per_fps = 17.0 / 35.0;
        writeln!(
            out,
            "\n=== Projected Shareware DOOM v1.9 Performance (First-Principles) ==="
        )?;
        writeln!(
            out,
            "  Real PS2 R5900 (294.9 MHz, no L2):      ~{x86_mhz_hw:.2} MHz x86 -> ~{:.1} FPS (35 FPS ceiling)",
            (x86_mhz_hw / mhz_per_fps).min(35.0)
        )?;
        writeln!(
            out,
            "  PCSX2 TOOL 128 MiB (100% EE clock):     ~{x86_mhz_pcsx2_100:.2} MHz x86 -> ~{:.1} FPS",
            (x86_mhz_pcsx2_100 / mhz_per_fps).min(35.0)
        )?;
        writeln!(
            out,
            "  PCSX2 TOOL 128 MiB (180% EE overclock): ~{x86_mhz_pcsx2_180:.2} MHz x86 -> ~{:.1} FPS",
            (x86_mhz_pcsx2_180 / mhz_per_fps).min(35.0)
        )?;
        writeln!(
            out,
            "  PCSX2 TOOL 128 MiB (300% EE overclock): ~{x86_mhz_pcsx2_300:.2} MHz x86 -> ~{:.1} FPS",
            (x86_mhz_pcsx2_300 / mhz_per_fps).min(35.0)
        )?;

        if total_illegal > 0 || total_short_loops > 0 || failed_count > 0 {
            return Err(format!(
            "R5900 audit failed: illegal={total_illegal}, short_loops={total_short_loops}, failed={failed_count}"
        )
        .into());
        }
        Ok(())
    }
}

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
fn main() -> std::process::ExitCode {
    use std::io::Write;
    match model::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            let _ = writeln!(std::io::stderr(), "Error: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
)))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::SUCCESS
}
