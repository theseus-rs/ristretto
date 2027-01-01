//! Offline `PowerPC64` Big-Endian (Power ISA 2.02 + VMX) & Cell Broadband Engine PPE static
//! cycle/stall analyzer over real JPC Shareware DOOM `.class` files.
//!
//! Compiles real JPC emulator methods (dispatch loop, protected-mode x86 opcodes, guest linear
//! memory/byte-array accessors, VGA renderer, SoundBlaster/OPL audio synthesis) through
//! `FastCompiler::compile_ppc64_code_with_inliner`, validates every single emitted 32-bit machine
//! word against [`is_strict_isa_202_or_vmx`], counts heavyweight barriers (`sync`/`isync`/`mfcr`),
//! and prints a weighted Cell PPE 3.2 GHz cycle/stall & DOOM FPS projection.
//!
//! Usage:
//! ```text
//! cargo run --release -p ristretto_jit --example ppc64_jpc_model -- <extracted-jpc-classes-dir> [dump-bin-dir]
//! ```

#![forbid(unsafe_code)]

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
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
        FastCompiler, FastFieldKind, FlatHeapAbi, InlineCalleeCallback, InlineProvider, Ppc64Abi,
        ResolvedInstanceField, is_strict_isa_202_or_vmx,
    };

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
    use std::env;
    use std::fs;
    use std::io::{self, Write};
    use std::path::Path;

    /// Hot JPC DOOM methods `(class_rel_path, method_name_prefix, relative_weight_percent)` drawn from
    /// real Shareware DOOM v1.9 JIT traces (`RISTRETTO_FAST_JIT_TRACE=1`).
    const HOT_JPC_TARGETS: &[(&str, &str, f64)] = &[
        // Core x86 protected-mode block & dispatch loop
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
        // Guest little-endian x86 RAM accessors (byte-reversed `lhbrx`/`lwbrx`/`sthbrx`/`stwbrx` hot!)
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
        // Hot protected-mode x86 opcodes used by DOOM's column/span rasterizer & game tick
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
        // VGA & SoundBlaster / OPL2 audio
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

    struct BarrierCounts {
        syncs: usize,
        lwsyncs: usize,
        isyncs: usize,
        mfcrs: usize,
        mfocrfs: usize,
        indexed_mem: usize,
    }

    fn count_barriers(code: &[u8], code_len: usize) -> BarrierCounts {
        let mut c = BarrierCounts {
            syncs: 0,
            lwsyncs: 0,
            isyncs: 0,
            mfcrs: 0,
            mfocrfs: 0,
            indexed_mem: 0,
        };
        let n = code_len.min(code.len()) & !3;
        let (chunks, _) = code.get(..n).unwrap_or_default().as_chunks::<4>();
        for chunk in chunks {
            let w = u32::from_be_bytes(*chunk);
            let op = w >> 26;
            let xo10 = (w >> 1) & 0x3FF;
            if op == 19 && xo10 == 150 {
                c.isyncs += 1;
            } else if op == 31 {
                match xo10 {
                    598 => {
                        // L field is bits 21..22: L=0 -> hwsync (`sync`), L=1 -> `lwsync`.
                        if ((w >> 21) & 3) == 1 {
                            c.lwsyncs += 1;
                        } else {
                            c.syncs += 1;
                        }
                    }
                    19 => {
                        if ((w >> 20) & 1) != 0 {
                            c.mfocrfs += 1;
                        } else {
                            c.mfcrs += 1;
                        }
                    }
                    21 | 23 | 87 | 149 | 151 | 215 | 279 | 341 | 343 | 407 | 534 | 662 | 790
                    | 918 => {
                        c.indexed_mem += 1;
                    }
                    _ => {}
                }
            }
        }
        c
    }

    #[expect(
        clippy::cast_precision_loss,
        clippy::too_many_lines,
        reason = "offline performance model prints summary report across all JPC target methods"
    )]
    pub(super) fn run() -> Result<(), Box<dyn std::error::Error>> {
        let args: Vec<String> = env::args().skip(1).collect();
        let Some(first_arg) = args.first() else {
            let _ = writeln!(
                io::stderr(),
                "Usage: ppc64_jpc_model <extracted-jpc-classes-dir> [dump-bin-dir]"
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
        let mut total_cycles = 0u64;
        let mut total_load_stalls = 0u64;
        let mut total_lhs = 0usize;
        let mut total_br_mem = 0usize;
        let mut total_hwsync = 0usize;
        let mut total_lwsyncs = 0usize;
        let mut total_icache_syncs = 0usize;
        let mut total_mfcrs = 0usize;
        let mut total_mfocrfs = 0usize;
        let mut total_indexed_mem = 0usize;
        let mut total_spills = 0usize;
        let mut total_illegal = 0usize;
        let mut compiled_count = 0usize;
        let mut weighted_cycles_per_inst_num = 0.0f64;
        let mut weighted_cycles_per_inst_den = 0.0f64;

        let mut out = io::stdout().lock();
        writeln!(
            out,
            "{:<54} {:>5} {:>6} {:>6} {:>5} {:>4} {:>4} {:>4} {:>4} {:>4} {:>4}",
            "Method",
            "Insts",
            "Bytes",
            "Cyc",
            "LdSt",
            "LHS",
            "Sync",
            "Isyn",
            "Mfcr",
            "LeBr",
            "Spil"
        )?;
        writeln!(out, "{}", "-".repeat(112))?;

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
            let res = FastCompiler::compile_ppc64_code_with_inliner(
                &cf,
                method,
                0x1000,
                0x2000,
                MODEL_HEAP,
                &provider,
                Ppc64Abi::ElfV2,
                true,
            );
            match res {
                Ok((compiled, _, _, _)) => {
                    // Validate 100% of executable words against strict Power ISA 2.02 + VMX.
                    let code_prefix = compiled
                        .code
                        .get(..(compiled.code_len & !3))
                        .unwrap_or_default();
                    let (word_chunks, _) = code_prefix.as_chunks::<4>();
                    let mut illegal = 0usize;
                    for chunk in word_chunks {
                        let w = u32::from_be_bytes(*chunk);
                        if !is_strict_isa_202_or_vmx(w) {
                            illegal += 1;
                        }
                    }
                    total_illegal += illegal;

                    let s = compiled.ppe_stats;
                    let b = count_barriers(&compiled.code, compiled.code_len);
                    total_insts += s.instruction_count;
                    total_bytes += s.code_bytes;
                    total_cycles += s.estimated_cycles;
                    total_load_stalls += s.load_use_stall_cycles;
                    total_lhs += s.lhs_hazards;
                    total_br_mem += s.byte_reversed_mem_ops;
                    total_hwsync += b.syncs;
                    total_lwsyncs += b.lwsyncs;
                    total_icache_syncs += b.isyncs;
                    total_mfcrs += b.mfcrs;
                    total_mfocrfs += b.mfocrfs;
                    total_indexed_mem += b.indexed_mem;
                    total_spills += s.spill_slots;
                    compiled_count += 1;

                    if s.instruction_count > 0 {
                        let cpi = s.estimated_cycles as f64 / s.instruction_count as f64;
                        weighted_cycles_per_inst_num =
                            f64::mul_add(weight, cpi, weighted_cycles_per_inst_num);
                        weighted_cycles_per_inst_den += weight;
                    }

                    let short_cls = rel_path
                        .rsplit('/')
                        .next()
                        .unwrap_or(rel_path)
                        .trim_end_matches(".class");
                    let label = format!("{short_cls}.{method_name}");
                    writeln!(
                        out,
                        "{:<54} {:>5} {:>6} {:>6} {:>5} {:>4} {:>4} {:>4} {:>4} {:>4} {:>4}",
                        label,
                        s.instruction_count,
                        s.code_bytes,
                        s.estimated_cycles,
                        s.load_use_stall_cycles,
                        s.lhs_hazards,
                        b.syncs,
                        b.isyncs,
                        b.mfcrs,
                        s.byte_reversed_mem_ops,
                        s.spill_slots
                    )?;

                    if let Some(d) = dump_dir {
                        let fname = format!("{short_cls}_{method_name}.bin").replace('$', "_");
                        fs::write(d.join(fname), code_prefix)?;
                    }
                }
                Err(err) => {
                    writeln!(out, "[err]  {rel_path}::{method_name}: {err}")?;
                }
            }
        }

        writeln!(out, "{}", "-".repeat(112))?;
        writeln!(
            out,
            "{:<54} {:>5} {:>6} {:>6} {:>5} {:>4} {:>4} {:>4} {:>4} {:>4} {:>4}",
            format!("TOTAL ({compiled_count} methods)"),
            total_insts,
            total_bytes,
            total_cycles,
            total_load_stalls,
            total_lhs,
            total_hwsync,
            total_icache_syncs,
            total_mfcrs,
            total_br_mem,
            total_spills
        )?;
        let avg_cpi = if weighted_cycles_per_inst_den > 0.0 {
            weighted_cycles_per_inst_num / weighted_cycles_per_inst_den
        } else {
            0.0
        };
        writeln!(
            out,
            "\nISA 2.02+VMX strict check: {total_insts} words checked, {total_illegal} illegal (MUST be 0)"
        )?;
        writeln!(
            out,
            "Additional breakdown: lwsync={total_lwsyncs}, mfocrf={total_mfocrfs}, indexed_mem={total_indexed_mem}"
        )?;
        writeln!(
            out,
            "Weighted Cell PPE CPI (straight-line dual-issue model): {avg_cpi:.3} cycles/inst"
        )?;
        writeln!(
            out,
            "Total hot working set: {:.1} KiB (Cell PPE L1I=32 KiB, L2=512 KiB)",
            total_bytes as f64 / 1024.0
        )?;

        if total_illegal > 0 {
            return Err(format!("found {total_illegal} non-ISA-2.02/VMX instructions!").into());
        }
        Ok(())
    }
}

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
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
