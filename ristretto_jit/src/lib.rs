//! # Ristretto JIT
//!
//! [![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
//! [![Benchmarks](https://img.shields.io/badge/%F0%9F%90%B0_bencher-enabled-6ec241)](https://bencher.dev/perf/theseus-rs-ristretto)
//! [![License](https://img.shields.io/crates/l/ristretto_jit)](https://github.com/theseus-rs/ristretto#license)
//! [![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)
//!
//! Ristretto JIT provides a Cranelift-backed Just-In-Time compiler for the Ristretto VM. It lowers
//! JVM bytecode directly against the flat Generational Immix heap layout with inline TLAB bump
//! allocation, flat card-marking and guarded SATB write barriers, single-load backedge safepoint
//! polls, stack-allocated shadow frames, per-site inline caches, bounded callee inlining, direct
//! JIT-to-JIT calls, and structured exception dispatch.
//!
//! ## Platform Support
//!
//! JIT compilation is enabled on:
//!
//! - `x86_64` (Linux, macOS, Windows, BSD) — native Cranelift machine code
//! - `aarch64` (Linux, macOS, Windows, BSD) — native Cranelift machine code
//! - `riscv64` (Linux) — native Cranelift machine code
//! - `powerpc64` big-endian (Linux) — custom Power ISA 2.02 + VMX/`AltiVec` machine code
//! - `mips` little-endian (Linux) — custom MIPS32 O32 (`PlayStation` 2 R5900-compatible) machine code
//! - `wasm32` (`wasm32-unknown-unknown`, `wasm32-wasip3`) — Cranelift CLIF
//!   mid-end with structured WebAssembly lowering and dynamic module instantiation
//!
//! Other platforms (such as non-Wasm 32-bit targets and unsupported big-endian architectures)
//! execute cleanly on the Ristretto VM interpreter.
//!
//! ## Exclusions
//!
//! Methods containing any of the following remain interpreted:
//!
//! - Legacy `jsr` / `jsr_w` / `ret` / `ret_w` subroutines
//! - `native` or `abstract` methods, or methods exceeding [`CALL_ARGUMENT_CAPACITY`] parameters

#![allow(unsafe_code)]
#![cfg_attr(
    all(
        test,
        any(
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
        )
    ),
    expect(
        clippy::panic_in_result_fn,
        reason = "unit tests use assertions with Result-returning tests"
    )
)]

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
mod control_flow_graph;
mod error;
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
pub mod fast;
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
mod instruction;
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
mod local_type;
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
mod local_variables;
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
mod operand_stack;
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
mod reference_liveness;
#[cfg(all(
    test,
    not(target_family = "wasm"),
    any(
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
    )
))]
mod test;

pub use error::{Error, Result};

use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_classfile::{ClassFile, FieldType, Method, MethodAccessFlags};

/// The JIT compiler's first reason for leaving a method interpreted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompilationRejection {
    /// Stable reason code used by the VM execution profiler.
    pub reason: &'static str,
    /// Original JVM byte offset and opcode when an instruction was rejected.
    pub bytecode: Option<(usize, u8)>,
}

/// Maximum reference root slots spilled into a single compiled shadow frame.
pub const FRAME_ROOT_CAPACITY: usize = 4096;

/// Maximum logical arguments (including an instance receiver) supported by the compiled call ABI.
pub const CALL_ARGUMENT_CAPACITY: usize = 255;

/// Maximum bytecode byte offset eligible for fast JIT compilation (matching `HotSpot`'s
/// `-XX:HugeMethodLimit=8000`) so giant one-shot resource/table initializers stay interpreted.
pub const HUGE_METHOD_BYTECODE_LIMIT: usize = 8000;

/// Returns `Some(CompilationRejection)` explaining why `method` cannot be compiled by the JIT on
/// this target, or `None` if it is eligible for compilation.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "checks target ABI, method flags, descriptor, bytecode size limit, and jsr/ret expandability"
)]
pub fn rejection_in(class_file: &ClassFile<'_>, method: &Method) -> Option<CompilationRejection> {
    if cfg!(not(any(
        target_family = "wasm",
        all(
            target_arch = "mips",
            target_endian = "little",
            target_os = "linux"
        ),
        all(
            target_arch = "powerpc64",
            target_endian = "big",
            target_os = "linux"
        ),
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
    ))) {
        return Some(CompilationRejection {
            reason: "unsupported_target",
            bytecode: None,
        });
    }
    if method.access_flags.contains(MethodAccessFlags::NATIVE) {
        return Some(CompilationRejection {
            reason: "native_method",
            bytecode: None,
        });
    }
    if method.access_flags.contains(MethodAccessFlags::ABSTRACT) {
        return Some(CompilationRejection {
            reason: "abstract_method",
            bytecode: None,
        });
    }
    let Some((instructions, exception_table)) = method.attributes.iter().find_map(|attr| {
        if let Attribute::Code {
            code,
            exception_table,
            ..
        } = attr
        {
            Some((code, exception_table))
        } else {
            None
        }
    }) else {
        return Some(CompilationRejection {
            reason: "missing_code",
            bytecode: None,
        });
    };
    #[cfg(not(all(
        not(target_family = "wasm"),
        any(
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
        )
    )))]
    let _ = exception_table;
    if instructions.is_empty() {
        return Some(CompilationRejection {
            reason: "empty_code",
            bytecode: None,
        });
    }
    let Ok(desc) = class_file
        .constant_pool
        .try_get_utf8(method.descriptor_index)
    else {
        return Some(CompilationRejection {
            reason: "invalid_descriptor",
            bytecode: None,
        });
    };
    let Ok((params, _)) = FieldType::parse_method_descriptor(desc) else {
        return Some(CompilationRejection {
            reason: "invalid_descriptor",
            bytecode: None,
        });
    };
    let is_static = method.access_flags.contains(MethodAccessFlags::STATIC);
    if params.len() + usize::from(!is_static) > CALL_ARGUMENT_CAPACITY {
        return Some(CompilationRejection {
            reason: "too_many_arguments",
            bytecode: None,
        });
    }
    for (bci, ins) in Instruction::with_offsets(instructions) {
        if bci >= HUGE_METHOD_BYTECODE_LIMIT {
            return Some(CompilationRejection {
                reason: "huge_method",
                bytecode: Some((bci, ins.code())),
            });
        }
        if matches!(
            ins,
            Instruction::Jsr(_)
                | Instruction::Jsr_w(_)
                | Instruction::Ret(_)
                | Instruction::Ret_w(_)
        ) {
            #[cfg(all(
                not(target_family = "wasm"),
                any(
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
                )
            ))]
            if fast::expand_jsr_subroutines(instructions, exception_table).is_some() {
                break;
            }
            return Some(CompilationRejection {
                reason: "unsupported_instruction",
                bytecode: Some((bci, ins.code())),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::ConstantPool;

    #[test]
    fn rejection_in_empty_code_and_invalid_descriptors() -> Result<()> {
        let mut pool = ConstantPool::default();
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("m")?;
        let valid_desc = pool.add_utf8("()V")?;
        let bad_desc = pool.add_utf8("NOT_A_DESCRIPTOR")?;
        let cf = ClassFile {
            constant_pool: pool,
            ..Default::default()
        };

        let empty_code_method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: valid_desc,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack: 0,
                max_locals: 0,
                code: Vec::new(),
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        };
        assert_eq!(
            rejection_in(&cf, &empty_code_method),
            Some(CompilationRejection {
                reason: "empty_code",
                bytecode: None,
            })
        );

        let missing_desc_method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: 999,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack: 0,
                max_locals: 0,
                code: vec![Instruction::Return],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        };
        assert_eq!(
            rejection_in(&cf, &missing_desc_method),
            Some(CompilationRejection {
                reason: "invalid_descriptor",
                bytecode: None,
            })
        );

        let malformed_desc_method = Method {
            descriptor_index: bad_desc,
            ..missing_desc_method
        };
        assert_eq!(
            rejection_in(&cf, &malformed_desc_method),
            Some(CompilationRejection {
                reason: "invalid_descriptor",
                bytecode: None,
            })
        );
        Ok(())
    }
}
