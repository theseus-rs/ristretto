//! Transitive source-dependency discovery for `-sourcepath` / `--source-path`.
//!
//! With no explicit source path, search the user classpath (defaulting to the current
//! directory). Prefer newer sources over binaries unless source selection is forced.

use crate::ast::{
    AstArena, Block, CompilationUnit, CompilationUnitKind, ExprId, ExprKind, ForInit, LambdaBody,
    MemberDecl, MethodRefReceiver, Stmt, StmtId, SwitchArmBody, SwitchLabel, TryResource, TypeDecl,
    TypeRef,
};
use crate::classpath::ClassPathIndex;
use crate::diagnostic::{Diagnostic, DiagnosticBag, DiagnosticCode};
use crate::encoding::SourceEncoding;
use crate::error::Result;
use crate::intern::Symbol;
use crate::options::CompilerOptions;
use crate::span::{FileId, SourceFile};
use crate::vfs::VirtualFileSystem;
use ahash::{AHashMap, AHashSet};
use indexmap::IndexSet;
use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use zip::ZipArchive;

/// Cached `.java` stems and immediate subdirectories at a single directory level.
struct DirEntries {
    java_stems: AHashSet<String>,
    subdirs: AHashSet<String>,
}

/// Map logical names to the selected physical entry. ZIPs need not contain
/// directory entries, and a versioned source can exist without a base entry.
struct SourceArchive {
    zip: ZipArchive<Box<dyn crate::vfs::SeekableInput>>,
    entries: AHashMap<String, (u16, usize)>,
}

impl SourceArchive {
    fn open(root: &Path, options: &CompilerOptions, vfs: &dyn VirtualFileSystem) -> Option<Self> {
        let mut zip = ZipArchive::new(vfs.open_seekable(root).ok()?).ok()?;
        let (target, _, _) = ClassPathIndex::archive_manifest(&mut zip, options.archive_target());
        let mut entries = AHashMap::new();
        for name in zip.file_names().flatten() {
            let Some((level, stem)) = name
                .strip_suffix(".java")
                .and_then(|stem| ClassPathIndex::versioned_entry(stem, target))
            else {
                continue;
            };
            if entries
                .get(stem)
                .is_none_or(|&(current, _)| level > current)
                && let Some(index) = zip.index_for_name(&name)
            {
                entries.insert(stem.to_owned(), (level, index));
            }
        }
        Some(Self { zip, entries })
    }
}

pub(crate) fn archive_packages(
    root: &Path,
    options: &CompilerOptions,
    vfs: &dyn VirtualFileSystem,
) -> AHashSet<String> {
    let Some(archive) = SourceArchive::open(root, options, vfs) else {
        return AHashSet::new();
    };
    archive
        .entries
        .keys()
        .filter_map(|name| name.rsplit_once('/').map(|(pkg, _)| pkg.to_owned()))
        .collect()
}

/// Lazy per-root directory cache that avoids redundant `stat`/`is_file` syscalls for missing paths.
struct SourceRootIndex {
    root: PathBuf,
    module: Symbol,
    is_patch: bool,
    use_empty_prefix: bool,
    dirs: AHashMap<String, Option<DirEntries>>,
    archive: Option<SourceArchive>,
}

impl SourceRootIndex {
    fn open(
        root: &Path,
        module: Symbol,
        is_patch: bool,
        options: &CompilerOptions,
        vfs: &dyn VirtualFileSystem,
    ) -> Option<Self> {
        if root
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("jar") || e.eq_ignore_ascii_case("zip"))
            && vfs.is_file(root)
        {
            let archive = SourceArchive::open(root, options, vfs)?;
            // ZIPs need not contain directory entries. Index only names and inflate
            // individual sources once they are selected by the dependency worklist.
            let mut listing = DirEntries {
                java_stems: AHashSet::new(),
                subdirs: AHashSet::new(),
            };
            for stem in archive.entries.keys() {
                if let Some((pkg, _)) = stem.split_once('/') {
                    listing.subdirs.insert(pkg.to_owned());
                } else {
                    listing.java_stems.insert(stem.to_owned());
                }
            }
            if listing.java_stems.is_empty() && listing.subdirs.is_empty() {
                return None;
            }
            let mut dirs = AHashMap::new();
            dirs.insert(String::new(), Some(listing));
            return Some(Self {
                root: root.to_owned(),
                module,
                is_patch,
                use_empty_prefix: false,
                dirs,
                archive: Some(archive),
            });
        }
        let (entries, use_empty_prefix) = match vfs.read_dir_typed(root) {
            Ok(v) if !v.is_empty() || root != Path::new(".") => (v, false),
            Ok(v) => match vfs.read_dir_typed(Path::new("")) {
                Ok(alt) if !alt.is_empty() => (alt, true),
                _ => (v, false),
            },
            Err(_) => return None,
        };
        let listing = classify_typed_entries(&entries);
        if listing.java_stems.is_empty() && listing.subdirs.is_empty() {
            return None;
        }
        let mut dirs = AHashMap::new();
        dirs.insert(String::new(), Some(listing));
        Some(Self {
            root: root.to_path_buf(),
            module,
            is_patch,
            use_empty_prefix,
            archive: None,
            dirs,
        })
    }

    fn root_listing(&self) -> Option<&DirEntries> {
        self.dirs.get("").and_then(Option::as_ref)
    }

    fn dir_path(&self, rel_dir: &str) -> PathBuf {
        if rel_dir.is_empty() {
            if self.use_empty_prefix {
                PathBuf::new()
            } else {
                self.root.clone()
            }
        } else if self.use_empty_prefix {
            PathBuf::from(rel_dir)
        } else {
            self.root.join(rel_dir)
        }
    }

    fn get_or_scan_dir(
        &mut self,
        rel_dir: &str,
        vfs: &dyn VirtualFileSystem,
    ) -> Option<&DirEntries> {
        if !self.dirs.contains_key(rel_dir) {
            let path = self.dir_path(rel_dir);
            let scanned = vfs
                .read_dir_typed(&path)
                .ok()
                .map(|entries| classify_typed_entries(&entries));
            self.dirs.insert(rel_dir.to_string(), scanned);
        }
        self.dirs.get(rel_dir).and_then(Option::as_ref)
    }

    fn find_java_file(&mut self, cand: &str, vfs: &dyn VirtualFileSystem) -> Option<PathBuf> {
        if let Some(archive) = &self.archive {
            archive.entries.get(cand)?;
            return Some(self.root.join(format!("{cand}.java")));
        }
        let (rel_dir, stem) = cand.rsplit_once('/').unwrap_or(("", cand));
        if !rel_dir.is_empty() {
            let mut prefix = String::new();
            for seg in rel_dir.split('/') {
                let has_sub = self
                    .get_or_scan_dir(&prefix, vfs)
                    .is_some_and(|d| d.subdirs.contains(seg));
                if !has_sub {
                    return None;
                }
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(seg);
            }
        }
        let found = self
            .get_or_scan_dir(rel_dir, vfs)
            .is_some_and(|d| d.java_stems.contains(stem));
        if !found {
            return None;
        }
        let rel_file = format!("{cand}.java");
        Some(if self.use_empty_prefix {
            PathBuf::from(rel_file)
        } else {
            self.root.join(rel_file)
        })
    }

    fn read_unit(
        &mut self,
        cand: &str,
        path: PathBuf,
        idx: usize,
        vfs: &dyn VirtualFileSystem,
        encoding: SourceEncoding,
        version: crate::SourceVersion,
    ) -> Result<(SourceFile, CompilationUnit, DiagnosticBag)> {
        let Some(archive) = &mut self.archive else {
            let (mut file, unit, bag) =
                crate::driver::read_source_unit(vfs, path, idx, encoding, version)?;
            if self.is_patch && self.use_empty_prefix {
                file.path = self.root.join(&file.path);
            }
            return Ok((file, unit, bag));
        };
        let mut bytes = Vec::new();
        let &(_, index) = archive
            .entries
            .get(cand)
            .ok_or(zip::result::ZipError::FileNotFound)?;
        archive.zip.by_index(index)?.read_to_end(&mut bytes)?;
        let (mut file, unit, bag) =
            crate::driver::parse_source_bytes(&bytes, path, idx, encoding, version);
        file.from_archive = true;
        Ok((file, unit, bag))
    }
}

fn classify_typed_entries(entries: &[(PathBuf, bool, bool)]) -> DirEntries {
    let mut java_stems = AHashSet::new();
    let mut subdirs = AHashSet::new();
    for (child, is_file, is_dir) in entries {
        let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some(stem) = name.strip_suffix(".java") {
            if !stem.is_empty() && *is_file {
                java_stems.insert(stem.to_string());
            }
        } else if *is_dir {
            subdirs.insert(name.to_string());
        }
    }
    DirEntries {
        java_stems,
        subdirs,
    }
}

/// Top-level filter built from all source roots' immediate `.java` stems and subdirectories,
/// optionally narrowed to the exact set of unloaded `.java` candidates on disk.
struct CandidateFilter {
    module_exports: AHashMap<String, Vec<String>>,
    transitive: AHashMap<String, Vec<String>>,
    root_java_stems: AHashSet<String>,
    root_subdirs: AHashSet<String>,
    /// When `Some`, every unloaded `.java` file under the source roots is known exactly (`"pkg/Type"`).
    unloaded_internal: Option<AHashSet<String>>,
    /// When `Some`, simple class names (`"Type"`) of unloaded `.java` files under the source roots.
    unloaded_stems: Option<AHashSet<String>>,
    /// When `Some`, exact internal package names (`"com/example"`) containing unloaded `.java` files.
    unloaded_packages: Option<AHashSet<String>>,
    /// When `Some`, first path segments (`"com"`, `"sun"`) of unloaded `.java` files.
    unloaded_top_dirs: Option<AHashSet<String>>,
}

impl CandidateFilter {
    fn module_packages(&self, module: String, packages: &mut Vec<String>) {
        let mut seen = AHashSet::new();
        let mut pending = vec![module];
        while let Some(name) = pending.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            if let Some(exports) = self.module_exports.get(&name) {
                packages.extend(
                    exports
                        .iter()
                        .filter(|pkg| self.allows_package(pkg))
                        .cloned(),
                );
            }
            if let Some(deps) = self.transitive.get(&name) {
                pending.extend(deps.iter().cloned());
            }
        }
    }

    fn allows(&self, cand: &str) -> bool {
        if let Some(exact) = &self.unloaded_internal {
            return exact.contains(cand);
        }
        if let Some((first, _)) = cand.split_once('/') {
            self.root_subdirs.contains(first)
        } else {
            self.root_java_stems.contains(cand)
        }
    }

    fn allows_simple(&self, name: &str) -> bool {
        self.unloaded_stems
            .as_ref()
            .is_none_or(|stems| stems.contains(name))
    }

    fn allows_package(&self, pkg: &str) -> bool {
        if let Some(pkgs) = &self.unloaded_packages {
            return pkgs.contains(pkg);
        }
        if pkg.is_empty() {
            !self.root_java_stems.is_empty()
        } else {
            self.root_subdirs
                .contains(pkg.split('/').next().unwrap_or(""))
        }
    }

    fn qualified_root_subdirs(&self) -> &AHashSet<String> {
        self.unloaded_top_dirs
            .as_ref()
            .unwrap_or(&self.root_subdirs)
    }
}

/// Fast path normalizer that canonicalizes each known source root at most once and normalizes
/// descendant paths lexically without per-file `canonicalize` syscalls.
struct FastPathNormalizer {
    roots: Vec<(PathBuf, PathBuf)>,
}

/// Join relative path components onto `base` using platform separators so verbatim Windows
/// `\\?\` paths never contain mixed `/` separators that defeat `PathBuf` equality.
fn join_normalized_rel(base: &Path, rel: &Path) -> PathBuf {
    let mut out = base.to_path_buf();
    for comp in rel.components() {
        if let std::path::Component::Normal(seg) = comp {
            out.push(seg);
        }
    }
    out
}

impl FastPathNormalizer {
    fn new<'a>(raw_roots: impl IntoIterator<Item = &'a Path>) -> Self {
        let mut seen = AHashSet::new();
        let mut all = Vec::new();
        for raw in raw_roots {
            if seen.insert(raw.to_path_buf()) {
                let canon = normalized_path(raw);
                all.push((raw.to_path_buf(), canon));
            }
        }
        // Sort shortest-first to drop non-symlink child roots covered by an ancestor root, then
        // reverse so any remaining nested symlinked roots match longest-first.
        all.sort_by_key(|(raw, _)| raw.as_os_str().len());
        let mut roots: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(all.len());
        for (raw, canon) in all {
            let covered = roots.iter().any(|(p_raw, p_canon)| {
                raw.strip_prefix(p_raw)
                    .is_ok_and(|rel| join_normalized_rel(p_canon, rel) == canon)
            });
            if !covered {
                roots.push((raw, canon));
            }
        }
        roots.reverse();
        Self { roots }
    }

    fn normalize(&self, path: &Path) -> PathBuf {
        let has_parent_dir = path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir));
        if !has_parent_dir {
            for (raw_root, canon_root) in &self.roots {
                if let Ok(rel) = path.strip_prefix(raw_root) {
                    return join_normalized_rel(canon_root, rel);
                }
                if let Ok(rel) = path.strip_prefix(canon_root) {
                    return join_normalized_rel(canon_root, rel);
                }
            }
        }
        normalized_path(path)
    }
}

/// Walk `root_indices` in parallel (bounded to `MAX_SCAN_DIRS` directories) and collect the exact
/// `(internal_name, simple_stem)` pairs of `.java` files on disk not already present in `loaded`.
///
/// Returns `None` if the directory budget is exceeded (caller falls back to lazy probing).
fn scan_unloaded_java_candidates(
    root_indices: &[SourceRootIndex],
    loaded: &AHashSet<PathBuf>,
    normalizer: &FastPathNormalizer,
    vfs: &dyn VirtualFileSystem,
) -> Option<(AHashSet<String>, AHashSet<String>)> {
    const MAX_SCAN_DIRS: usize = 8_192;
    let dirs_visited = std::sync::atomic::AtomicUsize::new(0);
    let aborted = std::sync::atomic::AtomicBool::new(false);

    let scan_root = |ri: &SourceRootIndex| -> Vec<(String, String)> {
        let mut found = Vec::new();
        if let Some(archive) = &ri.archive {
            for internal in archive.entries.keys() {
                if let Some(stem) = internal.rsplit('/').next() {
                    found.push((internal.to_owned(), stem.to_owned()));
                }
            }
            return found;
        }
        let mut stack: Vec<(PathBuf, String)> = vec![(ri.dir_path(""), String::new())];
        while let Some((dir_path, rel_prefix)) = stack.pop() {
            if aborted.load(std::sync::atomic::Ordering::Relaxed) {
                return found;
            }
            if dirs_visited.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= MAX_SCAN_DIRS {
                aborted.store(true, std::sync::atomic::Ordering::Relaxed);
                return found;
            }
            let Ok(entries) = vfs.read_dir_typed(&dir_path) else {
                continue;
            };
            for (child, is_file, is_dir) in entries {
                let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if is_dir {
                    // Directories with hyphens (e.g. javadoc `snippet-files`) are never valid Java packages.
                    if name.contains('-') {
                        continue;
                    }
                    let next_rel = if rel_prefix.is_empty() {
                        name.to_string()
                    } else {
                        format!("{rel_prefix}/{name}")
                    };
                    stack.push((child, next_rel));
                } else if is_file
                    && let Some(stem) = name.strip_suffix(".java")
                    && !stem.is_empty()
                    && stem != "module-info"
                    && stem != "package-info"
                {
                    let norm = normalizer.normalize(&child);
                    if !loaded.contains(&norm) {
                        let internal = if rel_prefix.is_empty() {
                            stem.to_string()
                        } else {
                            format!("{rel_prefix}/{stem}")
                        };
                        found.push((internal, stem.to_string()));
                    }
                }
            }
        }
        found
    };

    #[cfg(not(target_family = "wasm"))]
    let batches: Vec<Vec<(String, String)>> = if root_indices.len() >= 4 {
        use rayon::prelude::*;
        crate::driver::run_parallel(|| root_indices.par_iter().map(scan_root).collect())
    } else {
        root_indices.iter().map(scan_root).collect()
    };

    #[cfg(target_family = "wasm")]
    let batches: Vec<Vec<(String, String)>> = root_indices.iter().map(scan_root).collect();

    if aborted.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let mut internal = AHashSet::new();
    let mut stems = AHashSet::new();
    for batch in batches {
        for (int_name, stem) in batch {
            internal.insert(int_name);
            stems.insert(stem);
        }
    }
    Some((internal, stems))
}

/// Discover and parse transitive source dependencies referenced by `units` from
/// `options.source_path`, appending any newly loaded files/units in-place.
///
/// Returns the set of [`FileId`]s that were loaded implicitly from `-sourcepath` (used to honor
/// `-implicit:none`).
///
/// # Errors
///
/// Returns an error if an encoding is unsupported or a discovered source file cannot be read.
pub fn load_sourcepath_dependencies(
    files: &mut Vec<SourceFile>,
    units: &mut Vec<CompilationUnit>,
    diagnostics: &mut DiagnosticBag,
    options: &CompilerOptions,
    classpath: &ClassPathIndex,
    vfs: &dyn VirtualFileSystem,
    encoding: SourceEncoding,
) -> Result<AHashSet<FileId>> {
    load_dependencies(
        files,
        units,
        diagnostics,
        SourcePath {
            options,
            classpath,
            vfs,
            encoding,
        },
        &[],
    )
}

/// Check wildcard imports without compiling otherwise unused sources.
pub(crate) fn wildcard_packages<U: std::borrow::Borrow<CompilationUnit>>(
    units: &[U],
    options: &CompilerOptions,
    classpath: &ClassPathIndex,
    vfs: &dyn VirtualFileSystem,
) -> AHashSet<Symbol> {
    let default_root = [PathBuf::from(".")];
    let roots: &[PathBuf] = if options.source_path_specified || !options.source_path.is_empty() {
        options.source_path.as_slice()
    } else if !classpath.source_roots.is_empty() {
        &classpath.source_roots
    } else if options.class_path.is_empty() && options.use_default_class_path {
        &default_root
    } else {
        &options.class_path
    };
    let mut pending: AHashSet<_> = units
        .iter()
        .flat_map(|u| &u.borrow().imports)
        .filter(|i| matches!(i.kind, crate::ast::ImportKind::TypeOnDemand))
        .map(|imp| imp.name.to_internal())
        .collect();
    pending.retain(|pkg| {
        matches!(
            classpath.package_module(pkg),
            crate::classpath::ClassModule::NotFound
        )
    });
    let mut packages = AHashSet::new();
    for root in roots {
        if pending.is_empty() {
            break;
        }
        if vfs.is_file(root) {
            if let Some(archive) = SourceArchive::open(root, options, vfs) {
                for name in archive.entries.keys() {
                    if let Some((pkg, _)) = name.rsplit_once('/')
                        && pending.remove(pkg)
                    {
                        packages.insert(Symbol::intern(pkg));
                    }
                }
            }
        } else {
            pending.retain(|pkg| {
                let found = vfs.read_dir_typed(&root.join(pkg)).is_ok_and(|entries| {
                    entries.iter().any(|(p, is_file, _)| {
                        *is_file && p.extension().is_some_and(|ext| ext == "java")
                    })
                });
                if found {
                    packages.insert(Symbol::intern(pkg));
                }
                !found
            });
        }
    }
    packages
}

pub(crate) struct SourcePath<'a> {
    pub options: &'a CompilerOptions,
    pub classpath: &'a ClassPathIndex,
    pub vfs: &'a dyn VirtualFileSystem,
    pub encoding: SourceEncoding,
}

#[expect(
    clippy::too_many_lines,
    reason = "Coordinates cached root indexing, parallel initial candidate collection, and transitive worklist loading"
)]
pub(crate) fn load_dependencies(
    files: &mut Vec<SourceFile>,
    units: &mut Vec<CompilationUnit>,
    diagnostics: &mut DiagnosticBag,
    SourcePath {
        options,
        classpath,
        vfs,
        encoding,
    }: SourcePath<'_>,
    signature_types: &[(FileId, Symbol)],
) -> Result<AHashSet<FileId>> {
    let mut implicit_ids = AHashSet::new();
    let read_unit = |path, idx| {
        crate::driver::read_source_unit(vfs, path, idx, encoding, options.source_version)
    };

    // Only visit source modules rooted by the input files and their requires closure.
    let module_matcher = crate::driver::ModuleRootMatcher::new(&options.module_source_path);
    let module_of_sym = |path: &Path| {
        module_matcher
            .module_of(path)
            .map_or(Symbol::EMPTY, |m| Symbol::intern(&m))
    };
    let mut module_roots = Vec::new();
    if !options.module_source_path.is_empty() {
        let mut module_info_idx: AHashMap<PathBuf, usize> = AHashMap::new();
        for (i, file) in files.iter().enumerate() {
            if file
                .path
                .file_name()
                .is_some_and(|n| n == "module-info.java")
            {
                module_info_idx.insert(normalized_path(&file.path), i);
            }
        }
        let mut required = AHashMap::new();
        let mut pending = VecDeque::new();
        for file in files.iter() {
            let Some(name) = module_matcher.module_of(&file.path) else {
                diagnostics.push(Diagnostic::error(
                    DiagnosticCode::HIERARCHY,
                    crate::Span::offsets(file.id, 0, 0),
                    "not in a module on the module source path",
                ));
                continue;
            };
            pending.push_back(name.clone());
            required.insert(name, file.id);
        }
        for module in &options.add_modules {
            if !module.starts_with("ALL-") && !classpath.has_module(module) {
                pending.push_back(module.clone());
                required.entry(module.clone()).or_insert(FileId::SYNTHETIC);
            }
        }
        let mut visited = AHashSet::new();
        while let Some(name) = pending.pop_front() {
            if !visited.insert(name.clone()) {
                continue;
            }
            let mut found = false;
            let mut seen_roots = AHashSet::new();
            for root in module_matcher.roots_for(&name) {
                if !seen_roots.insert(normalized_path(&root)) {
                    continue;
                }
                let path = root.join("module-info.java");
                let descriptor = if let Some(&i) = module_info_idx.get(&normalized_path(&path)) {
                    units.get(i)
                } else if vfs.is_file(&path) {
                    let idx = files.len();
                    let (file, unit, bag) = read_unit(path, idx)?;
                    implicit_ids.insert(file.id);
                    diagnostics.extend(bag.into_vec());
                    files.push(file);
                    units.push(unit);
                    units.last()
                } else {
                    None
                };
                if let Some(CompilationUnit {
                    kind: CompilationUnitKind::Modular(decl),
                    ..
                }) = descriptor
                {
                    if decl.name.to_dotted() != name || found {
                        diagnostics.push(Diagnostic::error(
                            DiagnosticCode::HIERARCHY,
                            decl.span,
                            format!(
                                "expected a single declaration of module {name}, found {}",
                                decl.name.to_dotted()
                            ),
                        ));
                    }
                    found = true;
                    for directive in &decl.directives {
                        if let crate::ast::ModuleDirective::Requires { module, .. } = directive {
                            let dependency = module.to_dotted();
                            if classpath.observable_module(&dependency) {
                                pending.push_back(dependency);
                            }
                        }
                    }
                }
                if vfs.is_dir(&root) {
                    module_roots.push((root, Symbol::intern(&name)));
                }
            }
            if !found && let Some(&file) = required.get(&name) {
                diagnostics.push(Diagnostic::error(
                    DiagnosticCode::HIERARCHY,
                    crate::Span::offsets(file, 0, 0),
                    format!("module {name} has no module-info.java"),
                ));
            }
        }
    }
    let default_path = [PathBuf::from(".")];
    let using_default_cwd_root = options.module_source_path.is_empty()
        && !options.source_path_specified
        && options.source_path.is_empty()
        && options.class_path.is_empty()
        && options.use_default_class_path;
    let roots: &[PathBuf] = if options.source_path_specified || !options.source_path.is_empty() {
        &options.source_path
    } else if !options.module_source_path.is_empty() {
        &[]
    } else if using_default_cwd_root {
        &default_path
    } else if !options.class_path.is_empty() && !classpath.source_roots.is_empty() {
        &classpath.source_roots
    } else {
        &options.class_path
    };
    if module_roots.is_empty() && roots.is_empty() && options.patch_modules.is_empty() {
        return Ok(implicit_ids);
    }

    let mut root_indices: Vec<SourceRootIndex> = Vec::new();
    for (mod_name, patch_paths) in &options.patch_modules {
        let mod_sym = Symbol::intern(mod_name);
        for r in patch_paths {
            if let Some(ri) = SourceRootIndex::open(r, mod_sym, true, options, vfs) {
                root_indices.push(ri);
            }
        }
    }
    for (r, m) in &module_roots {
        if let Some(ri) = SourceRootIndex::open(r, *m, false, options, vfs) {
            root_indices.push(ri);
        }
    }
    for r in roots {
        let m = module_of_sym(r);
        if let Some(ri) = SourceRootIndex::open(r, m, false, options, vfs) {
            root_indices.push(ri);
        }
    }
    if root_indices.is_empty() {
        return Ok(implicit_ids);
    }

    // In single-module mode the descriptor is an implicit input of the entire
    // source path, including when the requested class has no other dependencies.
    if options.source_version.supports_modules()
        && options.module_source_path.is_empty()
        && !options.source_path.is_empty()
        && !units
            .iter()
            .any(|u| matches!(u.kind, CompilationUnitKind::Modular(_)))
        && !files.iter().any(|f| f.path.ends_with("module-info.java"))
    {
        for root in root_indices.iter_mut().filter(|r| r.module.is_empty()) {
            if let Some(path) = root.find_java_file("module-info", vfs) {
                let (file, unit, bag) = root.read_unit(
                    "module-info",
                    path,
                    files.len(),
                    vfs,
                    encoding,
                    options.source_version,
                )?;
                implicit_ids.insert(file.id);
                files.push(file);
                units.push(unit);
                diagnostics.extend(bag.into_vec());
                break;
            }
        }
    }

    let path_normalizer = FastPathNormalizer::new(root_indices.iter().map(|ri| ri.root.as_path()));
    let mut loaded_paths: Option<AHashSet<PathBuf>> = None;

    let mut unloaded_internal: Option<AHashSet<String>> = None;
    let mut unloaded_stems: Option<AHashSet<String>> = None;
    let mut unloaded_packages: Option<AHashSet<String>> = None;
    let mut unloaded_top_dirs: Option<AHashSet<String>> = None;
    if files.len() >= 256 && !using_default_cwd_root {
        let loaded: AHashSet<PathBuf> = files
            .iter()
            .map(|sf| path_normalizer.normalize(&sf.path))
            .collect();
        if let Some((exact_internal, exact_stems)) =
            scan_unloaded_java_candidates(&root_indices, &loaded, &path_normalizer, vfs)
        {
            if exact_internal.is_empty() {
                return Ok(implicit_ids);
            }
            let mut pkgs = AHashSet::new();
            let mut top_dirs = AHashSet::new();
            for cand in &exact_internal {
                let pkg = cand.rsplit_once('/').map_or("", |(p, _)| p);
                pkgs.insert(pkg.to_string());
                if let Some((first, _)) = cand.split_once('/') {
                    top_dirs.insert(first.to_string());
                }
            }
            unloaded_internal = Some(exact_internal);
            unloaded_stems = Some(exact_stems);
            unloaded_packages = Some(pkgs);
            unloaded_top_dirs = Some(top_dirs);
        }
        loaded_paths = Some(loaded);
    }

    let mut roots_by_module: AHashMap<Symbol, Vec<usize>> = AHashMap::new();
    for (idx, ri) in root_indices.iter().enumerate() {
        roots_by_module.entry(ri.module).or_default().push(idx);
    }

    let mut filter = CandidateFilter {
        module_exports: AHashMap::new(),
        transitive: AHashMap::new(),
        root_java_stems: AHashSet::new(),
        root_subdirs: AHashSet::new(),
        unloaded_internal,
        unloaded_stems,
        unloaded_packages,
        unloaded_top_dirs,
    };
    for ri in &root_indices {
        if let Some(listing) = ri.root_listing() {
            filter
                .root_java_stems
                .extend(listing.java_stems.iter().cloned());
            filter.root_subdirs.extend(listing.subdirs.iter().cloned());
        }
    }

    // A module import can be the only reference to a simple name's package.
    for unit in units.iter() {
        if let CompilationUnitKind::Modular(decl) = &unit.kind {
            let name = decl.name.to_dotted();
            for directive in &decl.directives {
                match directive {
                    crate::ast::ModuleDirective::Exports { package, .. } => {
                        filter
                            .module_exports
                            .entry(name.clone())
                            .or_default()
                            .push(package.to_internal());
                    }
                    crate::ast::ModuleDirective::Requires {
                        module,
                        is_transitive: true,
                        ..
                    } => {
                        filter
                            .transitive
                            .entry(name.clone())
                            .or_default()
                            .push(module.to_dotted());
                    }
                    _ => {}
                }
            }
        }
    }

    // Later signature probes have already followed ordinary source references.
    let initial_batches: Vec<Vec<Candidate>> = if signature_types.is_empty() {
        let collect = |u: &CompilationUnit| collect_candidate_types(u, &filter);
        #[cfg(not(target_family = "wasm"))]
        {
            use rayon::prelude::*;
            if units.len() >= 8 {
                crate::driver::run_parallel(|| units.par_iter().map(collect).collect())
            } else {
                units.iter().map(collect).collect()
            }
        }
        #[cfg(target_family = "wasm")]
        units.iter().map(collect).collect()
    } else {
        std::iter::repeat_with(Vec::new).take(units.len()).collect()
    };

    if signature_types.is_empty() && initial_batches.iter().all(Vec::is_empty) {
        return Ok(implicit_ids);
    }

    let mut defined_types: AHashMap<Symbol, AHashSet<String>> = AHashMap::new();
    let mut probed_candidates: AHashSet<(Symbol, String)> = AHashSet::new();
    let mut candidate_queue: VecDeque<(Symbol, Candidate)> = VecDeque::new();
    let mut module_exports: AHashMap<String, Vec<Symbol>> = AHashMap::new();
    let mut requires: AHashMap<Symbol, Vec<(Symbol, bool)>> = AHashMap::new();
    let mut declared_modules: AHashSet<Symbol> = AHashSet::new();
    let mut single_module = Symbol::EMPTY;
    for ((unit, file), batch) in units.iter().zip(files.iter()).zip(initial_batches) {
        let owner = module_of_sym(&file.path);
        if let CompilationUnitKind::Modular(decl) = &unit.kind {
            if !owner.is_empty() {
                declared_modules.insert(owner);
            } else if options.module_source_path.is_empty() {
                single_module = Symbol::intern(&decl.name.to_dotted());
            }
            for directive in &decl.directives {
                match directive {
                    crate::ast::ModuleDirective::Exports { package, .. } => {
                        module_exports
                            .entry(package.to_internal())
                            .or_default()
                            .push(owner);
                    }
                    crate::ast::ModuleDirective::Requires {
                        module,
                        is_transitive,
                        ..
                    } => {
                        requires
                            .entry(owner)
                            .or_default()
                            .push((Symbol::intern(&module.to_dotted()), *is_transitive));
                    }
                    _ => {}
                }
            }
        }
        record_defined_types(unit, defined_types.entry(owner).or_default());
        candidate_queue.extend(batch.into_iter().map(|cand| (owner, cand)));
    }
    for &(file, name) in signature_types {
        if let Some(source) = files.get(file.index()) {
            let owner = module_of_sym(&source.path);
            let mut candidate = name.as_str();
            loop {
                if filter.allows(candidate) {
                    candidate_queue.push_back((
                        owner,
                        Candidate {
                            name: candidate.to_owned(),
                            shadowed_by: None,
                            deferred_scope: None,
                        },
                    ));
                }
                let Some((outer, _)) = candidate.rsplit_once('$') else {
                    break;
                };
                candidate = outer;
            }
        }
    }
    for exp in &options.add_exports {
        let owners = module_exports
            .entry(exp.package.replace('.', "/"))
            .or_default();
        let module = Symbol::intern(&exp.source_module);
        if !owners.contains(&module) {
            owners.push(module);
        }
    }

    let has_unowned_roots = roots_by_module.contains_key(&Symbol::EMPTY);
    let mut unlisted_module_roots: Vec<Symbol> = roots_by_module
        .keys()
        .copied()
        .filter(|m| !m.is_empty() && !declared_modules.contains(m))
        .collect();
    unlisted_module_roots.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    let mut reads = AHashMap::new();
    let mut deferred: Vec<(Symbol, Candidate)> = Vec::new();
    loop {
        let Some((owner, candidate)) = candidate_queue.pop_front() else {
            if deferred.is_empty() {
                break;
            }
            // Headers are now available for the complete superclass chain.
            // Only run a speculative header pass for real source files that
            // could collide with an inherited or statically imported type.
            let symbols = crate::sema::analyze_headers_configured(
                units,
                files,
                std::sync::Arc::new(classpath.shared_view()),
                options,
                vfs,
                false,
                &mut DiagnosticBag::new(),
            );
            for (owner, mut candidate) in deferred.drain(..) {
                if let Some((file, enclosing)) = candidate.deferred_scope.take() {
                    let simple = candidate.name.rsplit('/').next().unwrap_or_default();
                    let table = symbols.for_file(file);
                    let nested = |owner: &str| {
                        crate::sema::enter::find_nested_type_in_hierarchy(table, owner, simple)
                            .is_some()
                    };
                    if enclosing.is_some_and(|owner| nested(owner.as_str()))
                        || table
                            .import_scopes
                            .get(&file)
                            .and_then(|scope| scope.single_statics.get(simple))
                            .is_some_and(|imports| imports.iter().any(|(owner, _)| nested(owner)))
                    {
                        continue;
                    }
                }
                candidate_queue.push_back((owner, candidate));
            }
            continue;
        };
        if let Some(local) = &candidate.shadowed_by
            && (defined_types
                .get(&owner)
                .is_some_and(|types| types.contains(local))
                || classpath.has_binary_for_source(
                    local,
                    if owner.is_empty() {
                        single_module
                    } else {
                        owner
                    },
                ))
        {
            continue;
        }
        let cand = &candidate.name;
        if defined_types
            .get(&owner)
            .is_some_and(|types| types.contains(cand))
            || !probed_candidates.insert((owner, cand.clone()))
        {
            continue;
        }
        // Probe this module's own sources first, then the exporting module (if any), then
        // non-source module roots (such as `--patch-module` on binary modules) and non-module roots.
        // A private package in another parsed source module cannot supply a dependency.
        let exported_by = cand
            .rsplit_once('/')
            .and_then(|(pkg, _)| module_exports.get(pkg));
        let mut probe_buckets: smallvec::SmallVec<[Symbol; 4]> = smallvec::SmallVec::new();
        if !owner.is_empty() {
            probe_buckets.push(owner);
        }
        if let Some(exporters) = exported_by {
            // Independent module graphs can export identically named packages.
            // Only traverse the requires graph when the package is ambiguous.
            for &exp in exporters {
                if exp.is_empty() || owner == exp {
                    continue;
                }
                if exporters.len() == 1
                    || reads
                        .entry(owner)
                        .or_insert_with(|| readable_modules(owner, &requires))
                        .contains(&exp)
                {
                    probe_buckets.push(exp);
                }
            }
        } else {
            for &m in &unlisted_module_roots {
                if owner != m {
                    probe_buckets.push(m);
                }
            }
        }
        if has_unowned_roots && options.module_source_path.is_empty() {
            probe_buckets.push(Symbol::EMPTY);
        }

        'probe: for bucket_key in probe_buckets {
            // Fast O(1) skip: if this target module already defines `cand` among parsed sources,
            // no filesystem probe, stat, or canonicalize syscall is needed.
            if defined_types
                .get(&bucket_key)
                .is_some_and(|types| types.contains(cand))
            {
                break 'probe;
            }
            let Some(idxs) = roots_by_module.get(&bucket_key) else {
                continue;
            };
            for &ri_idx in idxs {
                let Some(ri) = root_indices.get_mut(ri_idx) else {
                    continue;
                };
                let Some(full_path) = ri.find_java_file(cand, vfs) else {
                    continue;
                };
                let target_module = if bucket_key.is_empty() {
                    single_module
                } else {
                    bucket_key
                };
                if !options.prefer_source
                    && !ri.is_patch
                    && classpath.has_binary_for_source(cand, target_module)
                {
                    let source_time = if let Some(archive) = &mut ri.archive {
                        archive.entries.get(cand).and_then(|&(_, idx)| {
                            ClassPathIndex::entry_modified(&mut archive.zip, idx)
                        })
                    } else {
                        std::fs::metadata(&full_path)
                            .and_then(|m| m.modified())
                            .ok()
                    };
                    if source_time
                        .zip(classpath.class_modified(cand, target_module))
                        .is_none_or(|(s, b)| s <= b)
                    {
                        break 'probe;
                    }
                }
                if candidate.deferred_scope.is_some() {
                    // A reference from a different class may still need this file.
                    probed_candidates.remove(&(owner, cand.clone()));
                    deferred.push((owner, candidate));
                    break 'probe;
                }
                let paths_set = loaded_paths.get_or_insert_with(|| {
                    files
                        .iter()
                        .map(|sf| path_normalizer.normalize(&sf.path))
                        .collect()
                });
                let canon = path_normalizer.normalize(&full_path);
                if !paths_set.insert(canon) {
                    break 'probe;
                }
                let parent = if ri.module.is_empty() {
                    module_of_sym(&full_path)
                } else {
                    ri.module
                };
                let (sf, cu, bag) = ri.read_unit(
                    cand,
                    full_path,
                    files.len(),
                    vfs,
                    encoding,
                    options.source_version,
                )?;
                let fid = sf.id;
                record_defined_types(&cu, defined_types.entry(parent).or_default());
                let more = collect_candidate_types(&cu, &filter);
                candidate_queue.extend(more.into_iter().map(|c| (parent, c)));
                files.push(sf);
                units.push(cu);
                diagnostics.extend(bag.into_vec());
                implicit_ids.insert(fid);
                break 'probe;
            }
        }
    }

    Ok(implicit_ids)
}

fn readable_modules(
    owner: Symbol,
    requires: &AHashMap<Symbol, Vec<(Symbol, bool)>>,
) -> AHashSet<Symbol> {
    let mut seen = AHashSet::new();
    let mut pending = vec![owner];
    while let Some(current) = pending.pop() {
        if !seen.insert(current) {
            continue;
        }
        if let Some(edges) = requires.get(&current) {
            pending.extend(edges.iter().filter_map(|&(name, transitive)| {
                (current == owner || transitive).then_some(name)
            }));
        }
    }
    seen
}

pub(crate) fn normalized_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

fn record_defined_types(unit: &CompilationUnit, defined: &mut AHashSet<String>) {
    let pkg = unit
        .package
        .as_ref()
        .map_or_else(String::new, |p| p.name.to_internal());
    if let CompilationUnitKind::Ordinary(types) = &unit.kind {
        for decl in types {
            if let Some(name) = decl.name() {
                let internal = if pkg.is_empty() {
                    name.name.as_str().to_string()
                } else {
                    format!("{pkg}/{}", name.name)
                };
                defined.insert(internal);
            }
        }
    }
}

struct RefCollector<'a> {
    arena: &'a AstArena,
    enclosing: String,
    inherited_scope: Option<Symbol>,
    type_bindings: Vec<Symbol>,
    bindings: Vec<Symbol>,
    need_simple: bool,
    root_subdirs: &'a AHashSet<String>,
    allowed_simple: Option<&'a AHashSet<String>>,
    simple: IndexSet<(String, Option<Symbol>), ahash::RandomState>,
    qualified: IndexSet<String, ahash::RandomState>,
}

impl<'a> RefCollector<'a> {
    fn new(arena: &'a AstArena, filter: &'a CandidateFilter, pkg: &str, need_simple: bool) -> Self {
        Self {
            arena,
            enclosing: if pkg.is_empty() {
                String::new()
            } else {
                format!("{pkg}/")
            },
            inherited_scope: None,
            type_bindings: Vec::new(),
            bindings: Vec::new(),
            need_simple,
            root_subdirs: filter.qualified_root_subdirs(),
            allowed_simple: filter.unloaded_stems.as_ref(),
            simple: IndexSet::default(),
            qualified: IndexSet::default(),
        }
    }

    fn bind_pattern(&mut self, pat: &crate::ast::Pattern) {
        match pat {
            crate::ast::Pattern::Type { name: Some(id), .. } => self.bindings.push(id.name),
            crate::ast::Pattern::Record { components, .. } => {
                for component in components {
                    self.bind_pattern(component);
                }
            }
            _ => {}
        }
    }

    fn bind_condition(&mut self, id: ExprId, outcome: bool) {
        crate::sema::check::visit_condition_patterns(self.arena, id, outcome, &mut |_, pat| {
            self.bind_pattern(pat);
        });
    }

    fn type_name(&mut self, name: &crate::ast::QualifiedName) {
        if let Some(first) = name.parts.first() {
            self.reference(&first.name);
            if self.root_subdirs.contains(first.name.as_str()) {
                self.qualified.insert(name.to_internal());
            }
        }
    }

    fn reference(&mut self, name: &str) {
        if self.need_simple
            && self.allowed_simple.is_none_or(|s| s.contains(name))
            && !self.type_bindings.iter().any(|bound| bound == name)
        {
            self.simple.insert((name.to_owned(), self.inherited_scope));
        }
    }
    fn type_parameters(&mut self, params: &[crate::ast::TypeParam]) {
        self.type_bindings
            .extend(params.iter().map(|p| p.name.name));
        for tp in params {
            annotation_refs(&tp.annotations, self.arena, self);
            for bound in &tp.bounds {
                collect_type_ref(bound, self);
            }
        }
    }
}

// A wildcard import is eligible only after lookup in the current package failed.
struct Candidate {
    name: String,
    shadowed_by: Option<String>,
    deferred_scope: Option<(FileId, Option<Symbol>)>,
}
fn collect_candidate_types(unit: &CompilationUnit, filter: &CandidateFilter) -> Vec<Candidate> {
    let pkg = unit
        .package
        .as_ref()
        .map_or_else(String::new, |p| p.name.to_internal());
    let mut wildcard_pkgs: Vec<String> = Vec::new();
    let mut out = Vec::new();
    let mut seen = AHashSet::new();

    let mut push_cand = |s: String, shadowed_by: Option<String>, deferred_scope| {
        if !s.is_empty()
            && filter.allows(&s)
            && seen.insert((s.clone(), shadowed_by.clone(), deferred_scope))
        {
            out.push(Candidate {
                name: s,
                shadowed_by,
                deferred_scope,
            });
        }
    };

    let mut imported = AHashSet::new();
    let mut static_names = AHashSet::new();
    for imp in &unit.imports {
        if let Some(id) = imp.name.parts.last() {
            match imp.kind {
                crate::ast::ImportKind::SingleType => {
                    imported.insert(id.name.as_str());
                }
                crate::ast::ImportKind::SingleStatic => {
                    static_names.insert(id.name.as_str());
                }
                _ => {}
            }
        }
        if matches!(imp.kind, crate::ast::ImportKind::Module) {
            filter.module_packages(imp.name.to_dotted(), &mut wildcard_pkgs);
            continue;
        }
        let Some(first) = imp.name.parts.first() else {
            continue;
        };
        if !(filter.root_subdirs.contains(first.name.as_str())
            || (imp.name.parts.len() == 1 && filter.root_java_stems.contains(first.name.as_str())))
        {
            continue;
        }
        let parts: Vec<&str> = imp.name.parts.iter().map(|p| p.name.as_str()).collect();
        if matches!(imp.kind, crate::ast::ImportKind::TypeOnDemand) {
            let wp = parts.join("/");
            if filter.allows_package(&wp) {
                wildcard_pkgs.push(wp);
            }
        }
        // Any type prefix can be the top-level declaration owning a nested type.
        for n in (2..=parts.len()).rev() {
            if let Some(prefix) = parts.get(..n) {
                push_cand(prefix.join("/"), None, None);
            }
        }
    }

    let pkg_relevant = filter.allows_package(&pkg);
    let need_simple = pkg_relevant || !wildcard_pkgs.is_empty();
    if !need_simple && filter.qualified_root_subdirs().is_empty() {
        return out;
    }

    let mut col = RefCollector::new(&unit.arena, filter, &pkg, need_simple);
    collect_unit_refs(unit, &mut col);

    for chain in col.qualified {
        push_cand(chain.clone(), None, None);
        if let Some((prefix, _)) = chain.rsplit_once('/') {
            push_cand(prefix.to_string(), None, None);
        }
    }

    for (simple, scope) in col.simple {
        if imported.contains(simple.as_str()) || !filter.allows_simple(&simple) {
            continue;
        }
        let local = if pkg.is_empty() {
            simple.clone()
        } else {
            format!("{pkg}/{simple}")
        };
        let deferred = (scope.is_some() || static_names.contains(simple.as_str()))
            .then_some((unit.file_id, scope));
        if pkg_relevant {
            push_cand(local.clone(), None, deferred);
        }
        for wp in &wildcard_pkgs {
            push_cand(format!("{wp}/{simple}"), Some(local.clone()), deferred);
        }
    }

    out
}

fn collect_unit_refs(unit: &CompilationUnit, col: &mut RefCollector<'_>) {
    if let Some(pkg) = &unit.package {
        annotation_refs(&pkg.annotations, &unit.arena, col);
    }
    match &unit.kind {
        CompilationUnitKind::Ordinary(types) => {
            for decl in types {
                collect_type_decl_refs(decl, &unit.arena, col);
            }
        }
        CompilationUnitKind::CompactSourceFile(members) => {
            for m in members {
                collect_member_refs(m, &unit.arena, col);
            }
        }
        CompilationUnitKind::Modular(module) => {
            annotation_refs(&module.annotations, &unit.arena, col);
            for directive in &module.directives {
                match directive {
                    crate::ast::ModuleDirective::Uses { service, .. } => col.type_name(service),
                    crate::ast::ModuleDirective::Provides { service, with, .. } => {
                        col.type_name(service);
                        for provider in with {
                            col.type_name(provider);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn collect_type_ref(ty: &TypeRef, col: &mut RefCollector<'_>) {
    let arena = col.arena;
    if let TypeRef::Array { annotations, .. }
    | TypeRef::Primitive { annotations, .. }
    | TypeRef::Wildcard { annotations, .. } = ty
    {
        annotation_refs(annotations, arena, col);
    }
    match ty {
        TypeRef::Named { segments, .. } => {
            if segments.len() == 1 {
                if col.need_simple
                    && let Some(seg) = segments.first()
                {
                    col.reference(&seg.name.name);
                }
            } else if segments.len() > 1
                && let Some(first) = segments.first()
            {
                if col.need_simple {
                    col.reference(&first.name.name);
                }
                if col.root_subdirs.contains(first.name.name.as_str()) {
                    let mut buf = String::new();
                    for (i, seg) in segments.iter().enumerate() {
                        if i > 0 {
                            buf.push('/');
                        }
                        buf.push_str(&seg.name.name);
                        if i >= 1 {
                            col.qualified.insert(buf.clone());
                        }
                    }
                }
            }
            for seg in segments {
                annotation_refs(&seg.annotations, arena, col);
                if let Some(targs) = &seg.type_args {
                    for ta in targs {
                        collect_type_ref(ta, col);
                    }
                }
            }
        }
        TypeRef::Array { element, .. } => collect_type_ref(element, col),
        TypeRef::Wildcard { bound, .. } => match bound {
            Some(crate::ast::WildcardBound::Extends(t) | crate::ast::WildcardBound::Super(t)) => {
                collect_type_ref(t, col);
            }
            None => {}
        },
        TypeRef::Intersection(ts, _) | TypeRef::Union(ts, _) => {
            for t in ts {
                collect_type_ref(t, col);
            }
        }
        TypeRef::Primitive { .. } | TypeRef::Void(_) | TypeRef::Var(_) | TypeRef::Error(_) => {}
    }
}

fn annotation_value_refs(
    value: &crate::ast::AnnotationValue,
    arena: &AstArena,
    col: &mut RefCollector<'_>,
) {
    use crate::ast::AnnotationValue;
    match value {
        AnnotationValue::Expr(e) => collect_expr_refs(*e, arena, col),
        AnnotationValue::Annotation(ann) => annotation_refs(std::slice::from_ref(ann), arena, col),
        AnnotationValue::Array(values, _) => {
            for value in values {
                annotation_value_refs(value, arena, col);
            }
        }
    }
}

fn annotation_refs(
    annotations: &[crate::ast::Annotation],
    arena: &AstArena,
    col: &mut RefCollector<'_>,
) {
    for ann in annotations {
        for arg in &ann.args {
            annotation_value_refs(&arg.value, arena, col);
        }
        col.type_name(&ann.name);
    }
}

fn bind_members(members: &[MemberDecl], col: &mut RefCollector<'_>) {
    for m in members {
        if let MemberDecl::Type(t) = m
            && let Some(name) = t.name()
        {
            col.type_bindings.push(name.name);
        }
        if let MemberDecl::Field(f) = m {
            col.bindings
                .extend(f.declarators.iter().map(|d| d.name.name));
        }
    }
}

fn collect_anonymous_refs(body: &[MemberDecl], arena: &AstArena, col: &mut RefCollector<'_>) {
    let start = col.bindings.len();
    let type_start = col.type_bindings.len();
    bind_members(body, col);
    for member in body {
        collect_member_refs(member, arena, col);
    }
    col.bindings.truncate(start);
    col.type_bindings.truncate(type_start);
}

fn collect_type_decl_refs(decl: &TypeDecl, arena: &AstArena, col: &mut RefCollector<'_>) {
    if let Some(m) = decl.modifiers() {
        annotation_refs(&m.annotations, arena, col);
    }
    let start = col.bindings.len();
    let type_start = col.type_bindings.len();
    let (members, inherits) = match decl {
        TypeDecl::Class(d) => {
            col.type_parameters(&d.type_params);
            if let Some(sc) = &d.extends {
                collect_type_ref(sc, col);
            }
            for iface in &d.implements {
                collect_type_ref(iface, col);
            }
            for perm in &d.permits {
                collect_type_ref(perm, col);
            }
            (&d.members, d.extends.is_some() || !d.implements.is_empty())
        }
        TypeDecl::Interface(d) => {
            col.type_parameters(&d.type_params);
            for iface in &d.extends {
                collect_type_ref(iface, col);
            }
            for perm in &d.permits {
                collect_type_ref(perm, col);
            }
            (&d.members, !d.extends.is_empty())
        }
        TypeDecl::Enum(d) => {
            for iface in &d.implements {
                collect_type_ref(iface, col);
            }
            (&d.members, !d.implements.is_empty())
        }
        TypeDecl::Record(d) => {
            col.type_parameters(&d.type_params);
            for comp in &d.components {
                annotation_refs(&comp.annotations, arena, col);
                collect_type_ref(&comp.ty, col);
            }
            for iface in &d.implements {
                collect_type_ref(iface, col);
            }
            (&d.members, !d.implements.is_empty())
        }
        TypeDecl::Annotation(d) => (&d.members, false),
        TypeDecl::Error(_) => return,
    };
    let enclosing_start = col.enclosing.len();
    let old_scope = col.inherited_scope;
    if col.need_simple
        && let Some(name) = decl.name()
    {
        col.enclosing.push_str(name.name.as_str());
        if inherits {
            col.inherited_scope = Some(Symbol::intern(&col.enclosing));
        }
        col.enclosing.push('$');
    }
    // Member declarations are in scope in the body, including enum constants.
    bind_members(members, col);
    if let TypeDecl::Enum(d) = decl {
        for c in &d.constants {
            annotation_refs(&c.annotations, arena, col);
            for &a in &c.args {
                collect_expr_refs(a, arena, col);
            }
            if let Some(body) = &c.body {
                collect_anonymous_refs(body, arena, col);
            }
        }
    }
    for m in members {
        collect_member_refs(m, arena, col);
    }
    col.inherited_scope = old_scope;
    col.enclosing.truncate(enclosing_start);
    col.bindings.truncate(start);
    col.type_bindings.truncate(type_start);
}

fn collect_member_refs(member: &MemberDecl, arena: &AstArena, col: &mut RefCollector<'_>) {
    let start = col.bindings.len();
    let type_start = col.type_bindings.len();
    match member {
        MemberDecl::Field(f) => {
            annotation_refs(&f.modifiers.annotations, arena, col);
            collect_type_ref(&f.ty, col);
            for d in &f.declarators {
                if let Some(aty) = &d.annotated_ty {
                    collect_type_ref(aty, col);
                }
                if let Some(e) = d.init {
                    collect_expr_refs(e, arena, col);
                }
            }
        }
        MemberDecl::Method(m) => {
            annotation_refs(&m.modifiers.annotations, arena, col);
            col.type_parameters(&m.type_params);
            if let Some(value) = &m.default_value {
                annotation_value_refs(value, arena, col);
            }
            collect_type_ref(&m.return_type, col);
            if let Some(rp) = &m.receiver_param {
                collect_type_ref(&rp.ty, col);
            }
            for p in &m.params {
                annotation_refs(&p.modifiers.annotations, arena, col);
                annotation_refs(&p.varargs_annotations, arena, col);
                col.bindings.push(p.name.name);
                collect_type_ref(&p.ty, col);
            }
            for th in &m.throws {
                collect_type_ref(th, col);
            }
            if let Some(body) = &m.body {
                collect_block_refs(body, arena, col);
            }
        }
        MemberDecl::Constructor(c) => {
            annotation_refs(&c.modifiers.annotations, arena, col);
            col.type_parameters(&c.type_params);
            if let Some(rp) = &c.receiver_param {
                collect_type_ref(&rp.ty, col);
            }
            for p in &c.params {
                annotation_refs(&p.modifiers.annotations, arena, col);
                annotation_refs(&p.varargs_annotations, arena, col);
                col.bindings.push(p.name.name);
                collect_type_ref(&p.ty, col);
            }
            for th in &c.throws {
                collect_type_ref(th, col);
            }
            collect_block_refs(&c.body, arena, col);
        }
        MemberDecl::CompactConstructor(cc) => {
            annotation_refs(&cc.modifiers.annotations, arena, col);
            collect_block_refs(&cc.body, arena, col);
        }
        MemberDecl::Initializer { block, .. } => {
            collect_block_refs(block, arena, col);
        }
        MemberDecl::Type(t) => collect_type_decl_refs(t, arena, col),
        MemberDecl::Empty(_) | MemberDecl::Error(_) => {}
    }
    col.bindings.truncate(start);
    col.type_bindings.truncate(type_start);
}

fn collect_block_refs(block: &Block, arena: &AstArena, col: &mut RefCollector<'_>) {
    let start = col.bindings.len();
    let type_start = col.type_bindings.len();
    for &s in arena.stmt_list(block.stmts) {
        if let Stmt::LocalType(t) = arena.stmt(s)
            && let Some(name) = t.name()
        {
            col.type_bindings.push(name.name);
        }
        collect_stmt_refs(s, arena, col);
    }
    col.type_bindings.truncate(type_start);
    col.bindings.truncate(start);
}

fn collect_stmt_refs(stmt_id: StmtId, arena: &AstArena, col: &mut RefCollector<'_>) {
    crate::grow_stack(|| collect_stmt_refs_inner(stmt_id, arena, col));
}

#[expect(
    clippy::too_many_lines,
    reason = "AST statement walker for sourcepath dependency discovery"
)]
fn collect_stmt_refs_inner(stmt_id: StmtId, arena: &AstArena, col: &mut RefCollector<'_>) {
    let start = col.bindings.len();
    match arena.stmt(stmt_id) {
        Stmt::Block(b) => collect_block_refs(b, arena, col),
        Stmt::LocalType(t) => collect_type_decl_refs(t, arena, col),
        Stmt::LocalVar(id, _) => {
            let v = arena.local_var(*id);
            annotation_refs(&v.modifiers.annotations, arena, col);
            collect_type_ref(&v.ty, col);
            for d in &v.declarators {
                if let Some(aty) = &d.annotated_ty {
                    collect_type_ref(aty, col);
                }
                col.bindings.push(d.name.name);
                if let Some(e) = d.init {
                    collect_expr_refs(e, arena, col);
                }
            }
        }
        Stmt::Expr(e, _)
        | Stmt::Throw { value: e, .. }
        | Stmt::Yield { value: e, .. }
        | Stmt::Return { value: Some(e), .. } => collect_expr_refs(*e, arena, col),
        Stmt::If {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            collect_expr_refs(*cond, arena, col);
            col.bind_condition(*cond, true);
            collect_stmt_refs(*then_branch, arena, col);
            col.bindings.truncate(start);
            if let Some(eb) = *else_branch {
                col.bind_condition(*cond, false);
                collect_stmt_refs(eb, arena, col);
            }
            col.bindings.truncate(start);
            if exits_branch(*then_branch, arena) {
                col.bind_condition(*cond, false);
            } else if else_branch.is_some_and(|eb| exits_branch(eb, arena)) {
                col.bind_condition(*cond, true);
            }
            return;
        }
        Stmt::While { cond, body, .. } => {
            collect_expr_refs(*cond, arena, col);
            col.bind_condition(*cond, true);
            collect_stmt_refs(*body, arena, col);
        }
        Stmt::DoWhile { body, cond, .. } => {
            collect_stmt_refs(*body, arena, col);
            collect_expr_refs(*cond, arena, col);
        }
        Stmt::For(f) => {
            if let Some(fi) = &f.init {
                match fi {
                    ForInit::LocalVar(v) => {
                        annotation_refs(&v.modifiers.annotations, arena, col);
                        collect_type_ref(&v.ty, col);
                        for d in &v.declarators {
                            if let Some(aty) = &d.annotated_ty {
                                collect_type_ref(aty, col);
                            }
                            col.bindings.push(d.name.name);
                            if let Some(e) = d.init {
                                collect_expr_refs(e, arena, col);
                            }
                        }
                    }
                    ForInit::Exprs(es) => {
                        for &e in arena.expr_list(*es) {
                            collect_expr_refs(e, arena, col);
                        }
                    }
                }
            }
            if let Some(c) = f.cond {
                collect_expr_refs(c, arena, col);
                col.bind_condition(c, true);
            }
            for &u in arena.expr_list(f.update) {
                collect_expr_refs(u, arena, col);
            }
            collect_stmt_refs(f.body, arena, col);
        }
        Stmt::EnhancedFor(ef) => {
            annotation_refs(&ef.modifiers.annotations, arena, col);
            collect_type_ref(&ef.ty, col);
            collect_expr_refs(ef.iterable, arena, col);
            col.bindings.push(ef.name.name);
            collect_stmt_refs(ef.body, arena, col);
        }
        Stmt::Synchronized(sync) => {
            collect_expr_refs(sync.expr, arena, col);
            collect_block_refs(&sync.body, arena, col);
        }
        Stmt::Try(t) => {
            for r in &t.resources {
                match r {
                    TryResource::VarDecl {
                        modifiers,
                        ty,
                        name,
                        init,
                        ..
                    } => {
                        annotation_refs(&modifiers.annotations, arena, col);
                        collect_type_ref(ty, col);
                        col.bindings.push(name.name);
                        collect_expr_refs(*init, arena, col);
                    }
                    TryResource::Expr(e) => collect_expr_refs(*e, arena, col),
                }
            }
            collect_block_refs(&t.body, arena, col);
            col.bindings.truncate(start);
            for c in &t.catches {
                annotation_refs(&c.modifiers.annotations, arena, col);
                collect_type_ref(&c.ty, col);
                col.bindings.push(c.name.name);
                collect_block_refs(&c.body, arena, col);
                col.bindings.pop();
            }
            if let Some(f) = &t.finally {
                collect_block_refs(f, arena, col);
            }
        }
        Stmt::Switch(sw) => collect_switch_refs(sw, arena, col),
        Stmt::Assert { cond, message, .. } => {
            collect_expr_refs(*cond, arena, col);
            if let Some(m) = *message {
                collect_expr_refs(m, arena, col);
            }
        }
        Stmt::Labeled { stmt: inner, .. } => collect_stmt_refs(*inner, arena, col),
        Stmt::ExplicitConstructorCall(call) => {
            if let Some(q) = call.qualifier {
                collect_expr_refs(q, arena, col);
            }
            for ta in &call.type_args {
                collect_type_ref(ta, col);
            }
            for &a in arena.expr_list(call.args) {
                collect_expr_refs(a, arena, col);
            }
        }
        Stmt::Empty(_)
        | Stmt::Error(_)
        | Stmt::Return { value: None, .. }
        | Stmt::Break { .. }
        | Stmt::Continue { .. } => {}
    }
    if !matches!(arena.stmt(stmt_id), Stmt::LocalVar(..)) {
        col.bindings.truncate(start);
    }
}

fn exits_branch(stmt: StmtId, arena: &AstArena) -> bool {
    match arena.stmt(stmt) {
        Stmt::Return { .. }
        | Stmt::Throw { .. }
        | Stmt::Break { .. }
        | Stmt::Continue { .. }
        | Stmt::Yield { .. } => true,
        Stmt::Block(b) => arena
            .stmt_list(b.stmts)
            .last()
            .is_some_and(|&id| exits_branch(id, arena)),
        _ => false,
    }
}

fn collect_switch_refs(sw: &crate::ast::SwitchBlock, arena: &AstArena, col: &mut RefCollector<'_>) {
    collect_expr_refs(sw.selector, arena, col);
    for arm in &sw.arms {
        let start = col.bindings.len();
        for lbl in &arm.labels {
            match lbl {
                SwitchLabel::Expr(e) => collect_expr_refs(*e, arena, col),
                SwitchLabel::Pattern(p) => {
                    collect_pattern_refs(p, arena, col);
                    col.bind_pattern(p);
                }
                SwitchLabel::Null(_) | SwitchLabel::Default(_) => {}
            }
        }
        if let Some(g) = arm.guard {
            collect_expr_refs(g, arena, col);
            col.bind_condition(g, true);
        }
        match &arm.body {
            SwitchArmBody::Block(b) => collect_block_refs(b, arena, col),
            SwitchArmBody::Expr(e) | SwitchArmBody::Throw(e, _) => {
                collect_expr_refs(*e, arena, col);
            }
            SwitchArmBody::Stmts(ss) => {
                for &s in arena.stmt_list(*ss) {
                    collect_stmt_refs(s, arena, col);
                }
            }
        }
        col.bindings.truncate(start);
    }
}

fn collect_pattern_refs(pat: &crate::ast::Pattern, arena: &AstArena, col: &mut RefCollector<'_>) {
    match pat {
        crate::ast::Pattern::Type { modifiers, ty, .. } => {
            annotation_refs(&modifiers.annotations, arena, col);
            collect_type_ref(ty, col);
        }
        crate::ast::Pattern::Record { ty, components, .. } => {
            collect_type_ref(ty, col);
            for c in components {
                collect_pattern_refs(c, arena, col);
            }
        }
        crate::ast::Pattern::Unnamed(_) => {}
    }
}

fn first_dotted_chain_ident(arena: &AstArena, mut id: ExprId) -> Option<&str> {
    loop {
        match &arena.expr(id).kind {
            ExprKind::Ident(ident) => return Some(ident.name.as_str()),
            ExprKind::FieldAccess { receiver, .. } => id = *receiver,
            _ => return None,
        }
    }
}

fn push_dotted_chain_parts<'a>(
    arena: &'a AstArena,
    mut id: ExprId,
    out: &mut Vec<&'a str>,
) -> bool {
    let start = out.len();
    loop {
        match &arena.expr(id).kind {
            ExprKind::Ident(ident) => {
                out.push(ident.name.as_str());
                if let Some(slice) = out.get_mut(start..) {
                    slice.reverse();
                }
                return true;
            }
            ExprKind::FieldAccess { receiver, name } => {
                out.push(name.name.as_str());
                id = *receiver;
            }
            _ => {
                out.truncate(start);
                return false;
            }
        }
    }
}

fn collect_receiver_refs(r: ExprId, arena: &AstArena, col: &mut RefCollector<'_>) {
    if let ExprKind::Ident(id) = &arena.expr(r).kind
        && col.need_simple
        && !col.bindings.contains(&id.name)
    {
        col.reference(&id.name);
    }
    collect_expr_refs(r, arena, col);
}

fn collect_expr_refs(expr_id: ExprId, arena: &AstArena, col: &mut RefCollector<'_>) {
    crate::grow_stack(|| collect_expr_refs_inner(expr_id, arena, col));
}

#[expect(
    clippy::too_many_lines,
    reason = "AST expression walker for sourcepath dependency discovery"
)]
fn collect_expr_refs_inner(expr_id: ExprId, arena: &AstArena, col: &mut RefCollector<'_>) {
    match &arena.expr(expr_id).kind {
        ExprKind::FieldAccess { receiver, .. } => {
            if let Some(first) = first_dotted_chain_ident(arena, *receiver) {
                if col.bindings.iter().any(|v| v == first) {
                    return;
                }
                if col.need_simple {
                    col.reference(first);
                }
                if col.root_subdirs.contains(first) {
                    let mut parts = Vec::with_capacity(4);
                    if push_dotted_chain_parts(arena, expr_id, &mut parts) && parts.len() >= 2 {
                        let mut buf = String::new();
                        for (i, part) in parts.iter().enumerate() {
                            if i > 0 {
                                buf.push('/');
                            }
                            buf.push_str(part);
                            if i >= 1 {
                                col.qualified.insert(buf.clone());
                            }
                        }
                    }
                }
            } else {
                collect_expr_refs(*receiver, arena, col);
            }
        }
        ExprKind::MethodCall(id) => {
            let mc = arena.method_call(*id);
            if let Some(r) = mc.receiver {
                collect_receiver_refs(r, arena, col);
            }
            for ta in &mc.type_args {
                collect_type_ref(ta, col);
            }
            for &a in arena.expr_list(mc.args) {
                collect_expr_refs(a, arena, col);
            }
        }
        ExprKind::NewClass(nc) => {
            if let Some(q) = nc.qualifier {
                collect_expr_refs(q, arena, col);
            }
            for ta in &nc.constructor_type_args {
                collect_type_ref(ta, col);
            }
            collect_type_ref(&nc.ty, col);
            for &a in arena.expr_list(nc.args) {
                collect_expr_refs(a, arena, col);
            }
            if let Some(body) = &nc.anonymous_body {
                collect_anonymous_refs(body, arena, col);
            }
        }
        ExprKind::NewArray(na) => {
            collect_type_ref(&na.element_type, col);
            for d in na.dims.iter().flatten() {
                collect_expr_refs(*d, arena, col);
            }
            if let Some(init) = &na.initializer {
                for &e in arena.expr_list(init.elements) {
                    collect_expr_refs(e, arena, col);
                }
            }
        }
        ExprKind::ArrayInit(init) => {
            for &e in arena.expr_list(init.elements) {
                collect_expr_refs(e, arena, col);
            }
        }
        ExprKind::Cast { ty, expr } => {
            collect_type_ref(ty, col);
            collect_expr_refs(*expr, arena, col);
        }
        ExprKind::InstanceOf(io) => {
            collect_expr_refs(io.expr, arena, col);
            match &io.check {
                crate::ast::InstanceOfCheck::Type(t) => collect_type_ref(t, col),
                crate::ast::InstanceOfCheck::Pattern(p) => {
                    collect_pattern_refs(p, arena, col);
                }
            }
        }
        ExprKind::ClassLiteral(ty) => collect_type_ref(ty, col),
        ExprKind::Binary { op, left, right }
            if matches!(
                op,
                crate::ast::BinaryOp::LogAnd | crate::ast::BinaryOp::LogOr
            ) =>
        {
            collect_expr_refs(*left, arena, col);
            let start = col.bindings.len();
            col.bind_condition(*left, *op == crate::ast::BinaryOp::LogAnd);
            collect_expr_refs(*right, arena, col);
            col.bindings.truncate(start);
        }
        ExprKind::Binary { left, right, .. }
        | ExprKind::Assign {
            target: left,
            value: right,
            ..
        }
        | ExprKind::ArrayAccess {
            array: left,
            index: right,
        } => {
            collect_expr_refs(*left, arena, col);
            collect_expr_refs(*right, arena, col);
        }
        ExprKind::Unary { expr: e, .. } | ExprKind::Paren(e) => {
            collect_expr_refs(*e, arena, col);
        }
        ExprKind::Conditional {
            cond,
            then_expr,
            else_expr,
        } => {
            collect_expr_refs(*cond, arena, col);
            let start = col.bindings.len();
            col.bind_condition(*cond, true);
            collect_expr_refs(*then_expr, arena, col);
            col.bindings.truncate(start);
            col.bind_condition(*cond, false);
            collect_expr_refs(*else_expr, arena, col);
            col.bindings.truncate(start);
        }
        ExprKind::Switch(sw) => collect_switch_refs(sw, arena, col),
        ExprKind::Lambda(lam) => {
            let start = col.bindings.len();
            if let crate::ast::LambdaParams::SingleInferred(id) = &lam.params {
                col.bindings.push(id.name);
            }
            if let crate::ast::LambdaParams::Inferred(ids) = &lam.params {
                col.bindings.extend(ids.iter().map(|p| p.name));
            }
            if let crate::ast::LambdaParams::Typed(ps) = &lam.params {
                for p in ps {
                    annotation_refs(&p.modifiers.annotations, arena, col);
                    annotation_refs(&p.varargs_annotations, arena, col);
                    col.bindings.push(p.name.name);
                    collect_type_ref(&p.ty, col);
                }
            }
            match &lam.body {
                LambdaBody::Expr(e) => collect_expr_refs(*e, arena, col),
                LambdaBody::Block(b) => collect_block_refs(b, arena, col),
            }
            col.bindings.truncate(start);
        }
        ExprKind::MethodRef(mr) => {
            match &mr.receiver {
                MethodRefReceiver::Type(ty) => collect_type_ref(ty, col),
                MethodRefReceiver::Expr(e) => collect_receiver_refs(*e, arena, col),
                MethodRefReceiver::Super(_, _) => {}
            }
            for ta in &mr.type_args {
                collect_type_ref(ta, col);
            }
        }
        ExprKind::Ident(_)
        | ExprKind::Literal(_)
        | ExprKind::This(_)
        | ExprKind::Super(_)
        | ExprKind::Error => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::Ident;
    use crate::span::Span;

    #[test]
    fn test_push_dotted_chain_parts_iterative_deep_and_non_chain() {
        let mut arena = AstArena::default();
        let mut expr = arena.alloc_expr(
            ExprKind::Ident(Ident::new("root", Span::SYNTHETIC)),
            Span::SYNTHETIC,
        );
        for _ in 0..5000 {
            expr = arena.alloc_expr(
                ExprKind::FieldAccess {
                    receiver: expr,
                    name: Ident::new("seg", Span::SYNTHETIC),
                },
                Span::SYNTHETIC,
            );
        }
        let mut parts = vec!["prefix"];
        assert!(push_dotted_chain_parts(&arena, expr, &mut parts));
        assert_eq!(parts.len(), 5002);
        assert_eq!(parts.first().copied(), Some("prefix"));
        assert_eq!(parts.get(1).copied(), Some("root"));
        assert_eq!(parts.last().copied(), Some("seg"));

        // Non-dotted chain (`this.seg`) returns false and preserves existing elements in `out`.
        let this_expr = arena.alloc_expr(ExprKind::This(None), Span::SYNTHETIC);
        let bad_chain = arena.alloc_expr(
            ExprKind::FieldAccess {
                receiver: this_expr,
                name: Ident::new("seg", Span::SYNTHETIC),
            },
            Span::SYNTHETIC,
        );
        let mut bad_parts = vec!["keep"];
        assert!(!push_dotted_chain_parts(&arena, bad_chain, &mut bad_parts));
        assert_eq!(bad_parts, vec!["keep"]);
    }
}
