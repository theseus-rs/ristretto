use super::emit_class::{self, EmittedClass};
use crate::ast::CompilationUnit;
use crate::error::Result;
use crate::options::CompilerOptions;
use crate::sema::env::{SymbolTable, UnitSema};
use crate::span::SourceFile;

/// Emit all `.class` files for `units` in parallel via `rayon` (sequential on WASM), streaming each
/// unit's batch directly to `sink` on the worker thread.
///
/// Streaming avoids buffering all emitted `.class` files in memory and overlaps CPU-bound bytecode
/// emission with disk writes.
///
/// # Errors
///
/// Returns an error if any class file fails codegen/serialization or `sink` returns an error.
#[expect(
    clippy::too_many_arguments,
    reason = "Streaming codegen pipeline takes compilation inputs, skip filter, and per-worker state/sink closures"
)]
pub fn emit_all_streaming<F, I, T>(
    units: &[CompilationUnit],
    files: &[SourceFile],
    table: &SymbolTable,
    semas: &[UnitSema],
    options: &CompilerOptions,
    skip_ids: Option<&ahash::AHashSet<crate::span::FileId>>,
    init: I,
    sink: F,
) -> Result<()>
where
    I: Fn() -> T + Send + Sync,
    F: Fn(&mut T, Vec<EmittedClass>) -> Result<()> + Sync,
{
    let process_one = |state: &mut T, (unit, sema): (&CompilationUnit, &UnitSema)| -> Result<()> {
        if let Some(skip) = skip_ids
            && skip.contains(&unit.file_id)
        {
            return Ok(());
        }
        let file = find_file(files, unit.file_id);
        let batch = emit_class::emit_unit(unit, file, table, sema, options)?;
        sink(state, batch)
    };

    #[cfg(not(target_family = "wasm"))]
    {
        use rayon::prelude::*;
        if units.len() >= 4 {
            return crate::driver::run_parallel(|| {
                units
                    .par_iter()
                    .zip(semas.par_iter())
                    .try_for_each_init(init, process_one)
            });
        }
    }

    let mut state = init();
    for pair in units.iter().zip(semas.iter()) {
        process_one(&mut state, pair)?;
    }
    Ok(())
}

/// Emit all `.class` files for `units` in parallel via `rayon` on native targets (sequential on WASM),
/// preserving per-unit batches without flattening or sorting.
///
/// # Errors
///
/// Returns an error if any class file fails bytecode generation, stack-map computation, or serialization.
pub fn emit_all_batches(
    units: &[CompilationUnit],
    files: &[SourceFile],
    table: &SymbolTable,
    semas: &[UnitSema],
    options: &CompilerOptions,
) -> Result<Vec<Vec<EmittedClass>>> {
    #[cfg(not(target_family = "wasm"))]
    {
        use rayon::prelude::*;
        if units.len() >= 4 {
            return crate::driver::run_parallel(|| {
                units
                    .par_iter()
                    .zip(semas.par_iter())
                    .map(|(unit, sema)| {
                        let file = find_file(files, unit.file_id);
                        emit_class::emit_unit(unit, file, table, sema, options)
                    })
                    .collect()
            });
        }
    }

    units
        .iter()
        .zip(semas.iter())
        .map(|(unit, sema)| {
            let file = find_file(files, unit.file_id);
            emit_class::emit_unit(unit, file, table, sema, options)
        })
        .collect()
}

/// Emit all `.class` files for `units` in parallel via `rayon` on native targets (sequential on WASM).
///
/// # Errors
///
/// Returns an error if any class file fails bytecode generation, stack-map computation, or serialization.
pub fn emit_all(
    units: &[CompilationUnit],
    files: &[SourceFile],
    table: &SymbolTable,
    semas: &[UnitSema],
    options: &CompilerOptions,
) -> Result<Vec<EmittedClass>> {
    let per_unit = emit_all_batches(units, files, table, semas, options)?;
    let total: usize = per_unit.iter().map(Vec::len).sum();
    let mut all = Vec::with_capacity(total);
    for batch in per_unit {
        all.extend(batch);
    }
    all.sort_by(|a, b| a.binary_name.cmp(&b.binary_name));
    Ok(all)
}

fn find_file(files: &[SourceFile], id: crate::span::FileId) -> &SourceFile {
    files
        .get(id.index())
        .filter(|f| f.id == id)
        .or_else(|| files.iter().find(|f| f.id == id))
        .unwrap_or_else(|| {
            static FALLBACK: std::sync::OnceLock<SourceFile> = std::sync::OnceLock::new();
            FALLBACK
                .get_or_init(|| SourceFile::new(crate::span::FileId::SYNTHETIC, "Unknown.java", ""))
        })
}
