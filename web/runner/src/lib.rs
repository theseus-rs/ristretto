//! Browser playground engine. `JShell` requests share a VM until the session ends.
//!
//! The component receives JSON requests and reads a Java runtime mounted at /jdk.
//! stdout carries JSON events; Java output is encoded as bytes so split UTF-8 writes survive.

mod gui;

use ristretto_classfile::{JAVA_8, JAVA_11, JAVA_17, JAVA_21, JAVA_25};
use ristretto_compiler::{
    ClassPathIndex, ColorMode, Compiler as RistrettoCompiler, CompilerOptions, DebugInfo,
    Error as RistrettoCompilerError, ErrorFormat, ProcMode, SourceUnit, SourceVersion,
    TargetVersion,
};
use ristretto_jar::{JarBuilder, list_jar_bytes};
use ristretto_javac::{
    CompiledClasses, Compiler, CompilerBackend, CompilerBuilder, Error as CompilerError, JavaSource,
};
use ristretto_javap::{
    ClassMetadata, Options as JavapOptions, Visibility, format_bytes_with_metadata,
};
use ristretto_jdeps::{AnalysisOptions, Verbosity, analyze_and_format_classes, descriptor};
use ristretto_lsp::{LspConfig, LspServer, OutgoingMessage, RpcResponse, jsonrpc::error_codes};
use ristretto_vm::{ClassPath, ClassPathEntry, ConfigurationBuilder, Memory, VM};
use serde::Deserialize;
use serde_json::json;
use std::cell::RefCell;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use tokio::sync::Mutex;

const OUTPUT_LIMIT: usize = 1024 * 1024;

struct RuntimePaths {
    java_home: PathBuf,
    workspace: PathBuf,
    languages: PathBuf,
}

impl Default for RuntimePaths {
    fn default() -> Self {
        // Native process tests supply isolated mounts; the browser uses the WASI defaults.
        Self {
            java_home: std::env::var_os("RISTRETTO_PLAYGROUND_JAVA_HOME")
                .map_or_else(|| PathBuf::from("/jdk"), PathBuf::from),
            workspace: std::env::var_os("RISTRETTO_PLAYGROUND_WORKSPACE")
                .map_or_else(|| PathBuf::from("/workspace"), PathBuf::from),
            languages: std::env::var_os("RISTRETTO_PLAYGROUND_LANGUAGES")
                .map_or_else(|| PathBuf::from("/languages"), PathBuf::from),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SourceFile {
    class_name: String,
    source: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "JSON request flags map directly to the playground protocol"
)]
struct Request {
    id: u32,
    action: Action,
    java_version: u16,
    class_name: String,
    source: String,
    #[serde(default)]
    files: Vec<SourceFile>,
    #[serde(default)]
    include_bytecode: bool,
    #[serde(default)]
    include_jar: bool,
    #[serde(default)]
    include_dependencies: bool,
    #[serde(default)]
    measure_collections: bool,
    #[serde(default)]
    language: Language,
    #[serde(default)]
    compiler: JavaCompiler,
    #[serde(default)]
    scala_version: Option<String>,
    #[serde(default)]
    operation: ShellOperation,
    #[serde(default)]
    cursor: i32,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ShellOperation {
    #[default]
    Input,
    Complete,
    Cancel,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Action {
    Compile,
    Check,
    Run,
    Jshell,
}

#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Language {
    #[default]
    Java,
    Kotlin,
    Groovy,
    Scala,
    Clojure,
}

#[derive(Debug, Default, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum JavaCompiler {
    #[default]
    Ristretto,
    OpenJdk,
}

fn emit(event: &serde_json::Value) -> io::Result<()> {
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, event)?;
    output.write_all(b"\n")?;
    output.flush()
}

#[derive(Debug)]
struct EventWriter {
    id: Arc<AtomicU32>,
    stream: &'static str,
    written: Arc<AtomicUsize>,
}

impl Write for EventWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let previous = self.written.fetch_add(buf.len(), Ordering::Relaxed);
        if previous.saturating_add(buf.len()) > OUTPUT_LIMIT {
            emit(
                &json!({"id": self.id.load(Ordering::Relaxed), "type": "error", "message": "Output exceeded 1 MiB; execution stopped."}),
            )?;
            shutdown();
            std::process::exit(1);
        }
        if !buf.is_empty() {
            emit(
                &json!({"id": self.id.load(Ordering::Relaxed), "type": "output", "stream": self.stream, "bytes": buf}),
            )?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stdout().flush()
    }
}

fn configuration(
    id: &Arc<AtomicU32>,
    written: &Arc<AtomicUsize>,
    paths: &RuntimePaths,
) -> ConfigurationBuilder {
    // Rust's WASI temp_dir implementation is unsupported; the browser mounts /tmp explicitly.
    #[cfg(target_family = "wasm")]
    let temporary_directory = "/tmp".to_string();
    #[cfg(not(target_family = "wasm"))]
    let temporary_directory = std::env::temp_dir().to_string_lossy().into_owned();
    let stream = |name| {
        Arc::new(Mutex::new(EventWriter {
            id: id.clone(),
            stream: name,
            written: written.clone(),
        }))
    };
    let builder = ConfigurationBuilder::new()
        .java_home(paths.java_home.clone())
        .interpreted(!cfg!(target_family = "wasm"))
        .stdin(Arc::new(Mutex::new(io::empty())))
        .stdout(stream("stdout"))
        .stderr(stream("stderr"))
        .add_system_property("user.dir", paths.workspace.to_string_lossy())
        .add_system_property("java.io.tmpdir", temporary_directory)
        .add_system_property("user.language", "en")
        .add_system_property("file.encoding", "UTF-8");
    // The bundled class libraries use Linux's POSIX filesystem provider on WASI.
    #[cfg(target_family = "wasm")]
    let builder = builder
        .max_heap_size(512 * 1024 * 1024)
        .add_system_property("os.name", "Linux")
        .wasm_jit_host(component::wasm_jit_host());
    builder
}

fn build_sources(request: &Request) -> Vec<JavaSource> {
    if request.files.is_empty() {
        vec![JavaSource::new(&request.class_name, &request.source)]
    } else {
        request
            .files
            .iter()
            .map(|file| JavaSource::new(&file.class_name, &file.source))
            .collect()
    }
}

fn build_source_units(request: &Request) -> Vec<SourceUnit> {
    if request.files.is_empty() {
        vec![SourceUnit::from_class_name(
            &request.class_name,
            request.source.as_str(),
        )]
    } else {
        request
            .files
            .iter()
            .map(|file| SourceUnit::from_class_name(&file.class_name, file.source.as_str()))
            .collect()
    }
}

fn source_version_for(version: u16) -> Result<SourceVersion, Box<dyn std::error::Error>> {
    match version {
        8 => Ok(SourceVersion::Java8),
        11 => Ok(SourceVersion::Java11),
        17 => Ok(SourceVersion::Java17),
        21 => Ok(SourceVersion::Java21),
        25 => Ok(SourceVersion::Java25),
        _ => Err("Unsupported Java version".into()),
    }
}

fn disassemble_classes(classes: &CompiledClasses) -> Vec<serde_json::Value> {
    let options = JavapOptions::verbose().with_visibility(Visibility::Private);
    let mut entries = Vec::with_capacity(classes.len());
    let mut total_bytes = 0usize;
    for (name, bytes) in classes {
        let source = format!("{}.class", name.replace('.', "/"));
        let metadata = ClassMetadata::from_bytes(bytes).with_source(source);
        let mut disassembly = match format_bytes_with_metadata(bytes, Some(&metadata), &options) {
            Ok(formatted) => formatted,
            Err(error) => format!("// Failed to disassemble {name}: {error}"),
        };
        if total_bytes.saturating_add(disassembly.len()) > OUTPUT_LIMIT {
            let remaining = OUTPUT_LIMIT.saturating_sub(total_bytes);
            let mut cut = remaining.min(disassembly.len());
            while cut > 0 && !disassembly.is_char_boundary(cut) {
                cut -= 1;
            }
            disassembly.truncate(cut);
            disassembly.push_str("\n// Output truncated at 1 MiB bytecode display limit.\n");
            total_bytes = OUTPUT_LIMIT;
        } else {
            total_bytes = total_bytes.saturating_add(disassembly.len());
        }
        entries.push(json!({
            "name": name,
            "size": bytes.len(),
            "disassembly": disassembly,
        }));
    }
    entries
}

struct PackagedJar {
    filename: String,
    size: usize,
    entries: Vec<String>,
    base64: String,
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk.first().copied().unwrap_or(0);
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let n = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        let idx0 = ((n >> 18) & 0x3F) as usize;
        let idx1 = ((n >> 12) & 0x3F) as usize;
        let idx2 = ((n >> 6) & 0x3F) as usize;
        let idx3 = (n & 0x3F) as usize;
        out.push(char::from(TABLE.get(idx0).copied().unwrap_or(b'A')));
        out.push(char::from(TABLE.get(idx1).copied().unwrap_or(b'A')));
        if chunk.len() > 1 {
            out.push(char::from(TABLE.get(idx2).copied().unwrap_or(b'A')));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(char::from(TABLE.get(idx3).copied().unwrap_or(b'A')));
        } else {
            out.push('=');
        }
    }
    out
}

fn package_jar(
    main_class: &str,
    classes: &CompiledClasses,
) -> Result<PackagedJar, Box<dyn std::error::Error>> {
    let mut builder = JarBuilder::new().main_class(main_class);
    let mut class_entries: Vec<(String, &[u8])> = classes
        .iter()
        .map(|(name, bytes)| (format!("{}.class", name.replace('.', "/")), bytes))
        .collect();
    class_entries.sort_by(|a, b| a.0.cmp(&b.0));
    for (entry_name, bytes) in class_entries {
        builder.push_bytes(entry_name, bytes.to_vec(), None);
    }
    let jar_bytes = builder.finish_bytes()?;
    let entries: Vec<String> = list_jar_bytes(&jar_bytes)?
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    let simple_name = main_class
        .rsplit('.')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("app");
    Ok(PackagedJar {
        filename: format!("{simple_name}.jar"),
        size: jar_bytes.len(),
        entries,
        base64: encode_base64(&jar_bytes),
    })
}

fn emit_packaged_jar(
    id: u32,
    main_class: &str,
    classes: &CompiledClasses,
) -> Result<(), Box<dyn std::error::Error>> {
    let packaged = package_jar(main_class, classes)?;
    emit(&json!({
        "id": id,
        "type": "jar",
        "filename": packaged.filename,
        "size": packaged.size,
        "entries": packaged.entries,
        "base64": packaged.base64,
    }))?;
    Ok(())
}

fn analyze_dependencies(id: u32, classes: &CompiledClasses) -> serde_json::Value {
    let class_entries: Vec<(&str, &[u8])> = classes.iter().collect();
    let options = AnalysisOptions::default().with_verbosity(Verbosity::Verbose);
    match analyze_and_format_classes("playground", &class_entries, &options) {
        Ok((report, mut summary)) => {
            if summary.len() > OUTPUT_LIMIT {
                let mut cut = OUTPUT_LIMIT;
                while cut > 0 && !summary.is_char_boundary(cut) {
                    cut -= 1;
                }
                summary.truncate(cut);
                summary.push_str("\n// Output truncated at 1 MiB dependency display limit.\n");
            }
            let mut per_class: std::collections::BTreeMap<&str, Vec<serde_json::Value>> =
                std::collections::BTreeMap::new();
            for &(name, _) in &class_entries {
                per_class.entry(name).or_default();
            }
            let mut jdk_internals = Vec::new();
            if let Some(archive) = report.archives.first() {
                for dep in &archive.class_dependencies {
                    per_class
                        .entry(dep.origin_class.as_str())
                        .or_default()
                        .push(json!({
                            "target": dep.target_class,
                            "package": dep.target_package,
                            "location": dep.target.kind.detail_label(),
                            "jdkInternal": dep.target.kind.is_jdk_internal(),
                            "missing": dep.target.kind.is_not_found(),
                        }));
                }
                for warning in &archive.jdk_internals {
                    jdk_internals.push(json!({
                        "origin": warning.origin_class,
                        "target": warning.target_class,
                        "module": warning.target_module,
                        "replacement": warning.replacement,
                    }));
                }
            }
            let class_list: Vec<serde_json::Value> = per_class
                .into_iter()
                .map(|(name, deps)| {
                    json!({
                        "name": name,
                        "package": descriptor::package_of(name),
                        "dependencies": deps,
                    })
                })
                .collect();
            json!({
                "id": id,
                "type": "dependencies",
                "summary": summary,
                "modules": report.module_names,
                "classes": class_list,
                "jdkInternals": jdk_internals,
            })
        }
        Err(error) => json!({
            "id": id,
            "type": "dependencies",
            "summary": format!("// Failed to analyze dependencies: {error}"),
            "modules": [],
            "classes": [],
            "jdkInternals": [],
        }),
    }
}

async fn new_openjdk_compiler(
    request: &Request,
    paths: &RuntimePaths,
) -> Result<CompilerSession, Box<dyn std::error::Error>> {
    let id = Arc::new(AtomicU32::new(request.id));
    let written = Arc::new(AtomicUsize::new(0));
    let config = configuration(&id, &written, paths).build()?;
    let compiler = CompilerBuilder::new()
        .configuration(config)
        .backend(CompilerBackend::OpenJdk)
        .build()
        .await?;
    Ok(CompilerSession {
        compiler,
        version: request.java_version,
        id,
        written,
    })
}

fn compile_with_ristretto(
    request: &Request,
    paths: &RuntimePaths,
    output_id: &Arc<AtomicU32>,
    written: &Arc<AtomicUsize>,
) -> Result<Option<CompiledClasses>, Box<dyn std::error::Error>> {
    let has_empty_class_name = if request.files.is_empty() {
        request.class_name.trim().is_empty()
    } else {
        request
            .files
            .iter()
            .any(|file| file.class_name.trim().is_empty())
    };
    if has_empty_class_name {
        return Err(CompilerError::InvalidArguments.into());
    }
    let source_version = source_version_for(request.java_version)?;
    let mut options = CompilerOptions {
        source_version,
        target_version: TargetVersion(source_version),
        java_home: Some(paths.java_home.clone()),
        use_default_class_path: false,
        debug_info: DebugInfo::all(),
        proc_mode: ProcMode::None,
        error_format: ErrorFormat::Annotated,
        color_mode: ColorMode::Always,
        ..CompilerOptions::default()
    };

    let cached = RISTRETTO_COMPILER.with(|cell| cell.borrow_mut().take());
    let cache = match cached {
        Some(cache)
            if cache.java_version == request.java_version && cache.java_home == paths.java_home =>
        {
            cache
        }
        _ => {
            let classpath = Arc::new(ClassPathIndex::from_options(&options)?);
            RistrettoCompilerCache {
                java_version: request.java_version,
                java_home: paths.java_home.clone(),
                classpath,
            }
        }
    };

    // Programs can create, replace or remove workspace classes between requests.
    // Share only the immutable JDK index, including after a failed lookup.
    options.class_path.push(paths.workspace.clone());
    let classpath = cache.classpath.with_user_classpath(&options)?;
    let compiler = RistrettoCompiler::with_classpath(options, Arc::new(classpath));
    if !request.measure_collections {
        RISTRETTO_COMPILER.with(|cell| *cell.borrow_mut() = Some(cache));
    }

    let units = build_source_units(request);
    let mut stderr = EventWriter {
        id: output_id.clone(),
        stream: "stderr",
        written: written.clone(),
    };
    match compiler.compile_sources(&units) {
        Ok(output) => {
            if !output.rendered_diagnostics.is_empty() {
                stderr.write_all(output.rendered_diagnostics.as_bytes())?;
                stderr.flush()?;
            }
            Ok(Some(CompiledClasses::from_map(output.classes)))
        }
        Err(RistrettoCompilerError::CompilationFailed { rendered, .. }) => {
            let reported = !rendered.is_empty();
            if reported {
                stderr.write_all(rendered.as_bytes())?;
                stderr.flush()?;
            }
            emit(&json!({
                "id": request.id,
                "type": "error",
                "message": "Compilation failed",
                "reported": reported,
            }))?;
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "top-level playground request dispatcher covering compile, run, script, and JShell"
)]
async fn execute(
    request: &Request,
    paths: &RuntimePaths,
) -> Result<(), Box<dyn std::error::Error>> {
    if ![JAVA_8, JAVA_11, JAVA_17, JAVA_21, JAVA_25]
        .iter()
        .any(|version| request.java_version == version.java())
    {
        return Err("Unsupported Java version".into());
    }
    let id = request.id;
    if request.action == Action::Jshell {
        if request.language != Language::Java {
            return Err("JShell requires Java".into());
        }
        COMPILER.with(|cell| *cell.borrow_mut() = None);
        RISTRETTO_COMPILER.with(|cell| *cell.borrow_mut() = None);
        return execute_jshell(request, paths).await;
    }
    if request.language != Language::Java {
        COMPILER.with(|cell| *cell.borrow_mut() = None);
        RISTRETTO_COMPILER.with(|cell| *cell.borrow_mut() = None);
        return execute_script(request, paths).await;
    }
    if request.action == Action::Check {
        return Err("Use Compile to check Java source".into());
    }
    emit(&json!({"id": id, "type": "phase", "phase": "compiling"}))?;
    let (output_id, written, classes) = match request.compiler {
        JavaCompiler::Ristretto => {
            COMPILER.with(|cell| *cell.borrow_mut() = None);
            let output_id = Arc::new(AtomicU32::new(id));
            let written = Arc::new(AtomicUsize::new(0));
            let Some(classes) = compile_with_ristretto(request, paths, &output_id, &written)?
            else {
                return Ok(());
            };
            (output_id, written, classes)
        }
        JavaCompiler::OpenJdk => {
            RISTRETTO_COMPILER.with(|cell| *cell.borrow_mut() = None);
            let previous = COMPILER.with(|cell| cell.borrow_mut().take());
            let session = match previous {
                Some(session) if session.version == request.java_version => session,
                _ => new_openjdk_compiler(request, paths).await?,
            };
            session.id.store(id, Ordering::Relaxed);
            session.written.store(0, Ordering::Relaxed);
            let output_id = session.id.clone();
            let written = session.written.clone();
            let sources = build_sources(request);
            let classes = match session
                .compiler
                .compile_sources(&sources, &["-proc:none", "-g"])
                .await
            {
                Ok(classes) => {
                    // Keep the compiler VM warm across requests unless measuring GC heap isolation.
                    if !request.measure_collections {
                        COMPILER.with(|cell| *cell.borrow_mut() = Some(session));
                    }
                    classes
                }
                Err(error) => {
                    // Format VM errors while the compiler still owns the throwable's GC heap.
                    let message = error.to_string();
                    let reported = matches!(error, CompilerError::CompilationFailed)
                        && written.load(Ordering::Relaxed) > 0;
                    if !request.measure_collections
                        && !matches!(
                            error,
                            CompilerError::Vm(_)
                                | CompilerError::ClassLoader(_)
                                | CompilerError::InternalError(_)
                        )
                    {
                        COMPILER.with(|cell| *cell.borrow_mut() = Some(session));
                    }
                    if reported {
                        emit(&json!({
                            "id": id,
                            "type": "error",
                            "message": message,
                            "reported": true,
                        }))?;
                        return Ok(());
                    }
                    return Err(message.into());
                }
            };
            (output_id, written, classes)
        }
    };
    emit(&json!({"id": id, "type": "compiled", "classes": classes.len()}))?;
    if request.include_bytecode {
        emit(&json!({
            "id": id,
            "type": "bytecode",
            "classes": disassemble_classes(&classes),
        }))?;
    }
    if request.include_jar {
        emit_packaged_jar(id, &request.class_name, &classes)?;
    }
    if request.include_dependencies {
        emit(&analyze_dependencies(id, &classes))?;
    }
    let mut done =
        serde_json::Map::from_iter([("id".into(), id.into()), ("type".into(), "done".into())]);
    if request.action == Action::Run {
        emit(&json!({"id": id, "type": "phase", "phase": "running"}))?;
        let memory = Memory::new("playground");
        classes.load_into(&memory).await?;
        let config = configuration(&output_id, &written, paths)
            .main_class(&request.class_name)
            .class_path(ClassPath::new(vec![ClassPathEntry::Memory(memory)]))
            .build()?;
        let vm = VM::new(config).await?;
        let collector = vm.garbage_collector();
        let before = request
            .measure_collections
            .then(|| collector.statistics())
            .transpose()?;
        if let Err(error) = vm.invoke_main(&[] as &[&str]).await {
            return report_vm_error(id, &vm, error).await;
        }
        if let Some(before) = before {
            let after = collector.statistics()?;
            done.insert("gc".into(), json!({
                "completed": after.collections_completed.checked_sub(before.collections_completed).ok_or("collection counter decreased")?,
                "objectsSwept": after.objects_swept.checked_sub(before.objects_swept).ok_or("sweep counter decreased")?,
                "bytesFreed": after.bytes_freed.checked_sub(before.bytes_freed).ok_or("refund counter decreased")?,
                "liveBytesBefore": before.bytes_live,
                "liveBytesAfter": after.bytes_live,
            }));
        }
    }
    emit(&done.into())?;
    Ok(())
}

async fn execute_script(
    request: &Request,
    paths: &RuntimePaths,
) -> Result<(), Box<dyn std::error::Error>> {
    if request.java_version != JAVA_25.java() {
        return Err("Scripts require the bundled Java 25 runtime".into());
    }
    if !matches!(request.action, Action::Check | Action::Run) {
        return Err("Scripts support Check and Run".into());
    }
    let scala_version = request.scala_version.as_deref().unwrap_or("3");
    if request.language == Language::Scala && !matches!(scala_version, "2.13" | "3") {
        return Err("Unsupported Scala version".into());
    }
    let bridge = match request.language {
        Language::Kotlin => "KotlinScript",
        Language::Groovy => "GroovyScript",
        Language::Scala => "ScalaScript",
        Language::Clojure => "ClojureScript",
        Language::Java => return Err("Expected a script language".into()),
    };
    let mut jars = std::fs::read_dir(&paths.languages)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()?;
    jars.retain(|path| {
        path.extension().is_some_and(|extension| extension == "jar")
            && path.file_name().is_none_or(|name| name != "jdk-api.jar")
    });
    jars.sort();
    if jars.is_empty() {
        return Err("Missing script runtime assets".into());
    }
    if request.language == Language::Scala {
        let classes = paths.workspace.join("classes");
        std::fs::create_dir_all(&classes)?;
        jars.push(classes);
    }
    let id = request.id;
    let output_id = Arc::new(AtomicU32::new(id));
    let written = Arc::new(AtomicUsize::new(0));
    let (phase, method) = if request.action == Action::Check {
        ("checking", "check(Ljava/lang/String;)V")
    } else {
        ("running", "run(Ljava/lang/String;)V")
    };
    emit(&json!({"id": id, "type": "phase", "phase": phase}))?;
    let config = configuration(&output_id, &written, paths)
        .class_path(ClassPath::from(jars.as_slice()))
        .add_system_property("ristretto.scala.version", scala_version)
        .add_system_property("ristretto.language.path", paths.languages.to_string_lossy())
        .add_system_property("java.awt.headless", "true")
        // The browser worker runs on one thread; fork/join work must stay on its caller.
        .add_system_property("java.util.concurrent.ForkJoinPool.common.parallelism", "0")
        .add_system_property("kotlin.environment.keepalive", "false")
        .add_system_property("sun.reflect.inflationThreshold", "2147483647")
        .build()?;
    let vm = VM::new(config).await?;
    let result = async {
        vm.invoke(bridge, method, &[request.source.as_str()])
            .await?;
        if request.action == Action::Check {
            emit(&json!({"id": id, "type": "checked"}))?;
        }
        Ok::<(), ristretto_vm::Error>(())
    }
    .await;
    if let Err(error) = result {
        return report_vm_error(id, &vm, error).await;
    }
    emit(&json!({"id": id, "type": "done"}))?;
    Ok(())
}

/// Finish a failed request without asking the UI to repeat Java's exception report.
async fn report_vm_error(
    id: u32,
    vm: &VM,
    error: ristretto_vm::Error,
) -> Result<(), Box<dyn std::error::Error>> {
    if let ristretto_vm::Error::Exit(exit_code) = error {
        if exit_code == 0 {
            emit(&json!({"id": id, "type": "done", "exitCode": exit_code}))?;
        } else {
            emit(&json!({
                "id": id,
                "type": "error",
                "message": format!("Java exited unsuccessfully (code {exit_code})."),
                "reported": false,
            }))?;
        }
        return Ok(());
    }
    // A throwable belongs to this VM's heap; format it before the VM is dropped.
    let message = error.to_string();
    let reported = if let ristretto_vm::Error::Throwable(throwable) = error {
        let result = async {
            let thread = vm
                .try_invoke(
                    "java.lang.Thread",
                    "currentThread()Ljava/lang/Thread;",
                    &[] as &[ristretto_vm::Value],
                )
                .await?;
            // Java supplies the thread name, stack trace, causes, and custom handlers.
            vm.invoke(
                "java.lang.Thread",
                "dispatchUncaughtException(Ljava/lang/Throwable;)V",
                &[thread, throwable],
            )
            .await
        }
        .await;
        result.is_ok()
    } else {
        false
    };
    emit(&json!({"id": id, "type": "error", "message": message, "reported": reported}))?;
    Ok(())
}

/// Decode and execute one host request, emitting its result as NDJSON on stdout.
///
/// The browser calls this repeatedly on a reactor, keeping `JShell`'s heap alive.
pub async fn handle_request(bytes: &[u8]) {
    let paths = RuntimePaths::default();
    match serde_json::from_slice::<Request>(bytes) {
        Ok(request) => {
            if let Err(error) = execute(&request, &paths).await {
                let _result =
                    emit(&json!({"id": request.id, "type": "error", "message": error.to_string()}));
            }
        }
        Err(error) => {
            let _result = emit(&json!({"id": 0, "type": "error", "message": error.to_string()}));
        }
    }
}

struct CompilerSession {
    compiler: Compiler,
    version: u16,
    id: Arc<AtomicU32>,
    written: Arc<AtomicUsize>,
}

struct RistrettoCompilerCache {
    java_version: u16,
    java_home: PathBuf,
    classpath: Arc<ClassPathIndex>,
}

struct LspSession {
    java_version: u16,
    java_home: PathBuf,
    classpath: Arc<ClassPathIndex>,
    server: LspServer,
}

struct ShellSession {
    vm: Arc<VM>,
    version: u16,
    id: Arc<AtomicU32>,
    written: Arc<AtomicUsize>,
}

#[derive(Deserialize)]
struct Reload {
    feedback: String,
    entries: Vec<ReloadEntry>,
}

#[derive(Deserialize)]
struct ReloadEntry {
    source: String,
    drop: bool,
}

#[cfg(target_family = "wasm")]
pub(crate) mod wasm_state {
    #[cfg(target_feature = "atomics")]
    compile_error!("playground wasm state requires single-threaded wasm (without atomics)");

    /// Instance-global storage that persists across WASI P3 component export calls.
    ///
    /// On `wasm32-wasip3`, `wasi-libc` allocates and destroys `thread_local!` storage on each
    /// component export invocation (`__wasm_task_hook`), which would otherwise drop active
    /// request futures and cached VM sessions between `start_request`, `poll_request`, and
    /// subsequent requests.
    pub(crate) struct WasmGlobal<T>(T);

    #[expect(
        unsafe_code,
        reason = "wasm32 without atomics is single-threaded; component exports execute sequentially on one instance"
    )]
    // SAFETY: Compilation fails above if `target_feature = "atomics"` is enabled, so only a single
    // thread accesses this static inside a Wasm instance.
    unsafe impl<T> Sync for WasmGlobal<T> {}

    impl<T> WasmGlobal<T> {
        pub(crate) const fn new(value: T) -> Self {
            Self(value)
        }

        pub(crate) fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
            f(&self.0)
        }
    }
}

#[cfg(target_family = "wasm")]
static SHELL: wasm_state::WasmGlobal<RefCell<Option<ShellSession>>> =
    wasm_state::WasmGlobal::new(RefCell::new(None));
#[cfg(target_family = "wasm")]
static COMPILER: wasm_state::WasmGlobal<RefCell<Option<CompilerSession>>> =
    wasm_state::WasmGlobal::new(RefCell::new(None));
#[cfg(target_family = "wasm")]
static RISTRETTO_COMPILER: wasm_state::WasmGlobal<RefCell<Option<RistrettoCompilerCache>>> =
    wasm_state::WasmGlobal::new(RefCell::new(None));
#[cfg(target_family = "wasm")]
static LSP_SESSION: wasm_state::WasmGlobal<RefCell<Option<LspSession>>> =
    wasm_state::WasmGlobal::new(RefCell::new(None));

#[cfg(not(target_family = "wasm"))]
thread_local! {
    static SHELL: RefCell<Option<ShellSession>> = const { RefCell::new(None) };
    static COMPILER: RefCell<Option<CompilerSession>> = const { RefCell::new(None) };
    static RISTRETTO_COMPILER: RefCell<Option<RistrettoCompilerCache>> = const { RefCell::new(None) };
    static LSP_SESSION: RefCell<Option<LspSession>> = const { RefCell::new(None) };
}

/// Initialize (or reset) the persistent in-memory Java LSP session for `java_version`.
///
/// # Errors
///
/// Returns a descriptive message if `java_version` is unsupported or the JDK index fails to load.
pub fn lsp_init(java_version: u16) -> Result<(), String> {
    lsp_init_with_paths(java_version, RuntimePaths::default())
}

fn lsp_init_with_paths(java_version: u16, paths: RuntimePaths) -> Result<(), String> {
    let source_version = source_version_for(java_version).map_err(|e| e.to_string())?;
    let options = CompilerOptions {
        source_version,
        target_version: TargetVersion(source_version),
        java_home: Some(paths.java_home.clone()),
        use_default_class_path: false,
        debug_info: DebugInfo::all(),
        proc_mode: ProcMode::None,
        ..CompilerOptions::default()
    };

    let cached_cp = LSP_SESSION.with(|cell| {
        let slot = cell.borrow();
        let session = slot.as_ref()?;
        (session.java_version == java_version && session.java_home == paths.java_home)
            .then(|| Arc::clone(&session.classpath))
    });
    let classpath = match cached_cp {
        Some(cp) => cp,
        None => Arc::new(ClassPathIndex::from_options(&options).map_err(|e| e.to_string())?),
    };

    let config = LspConfig {
        java_home: Some(paths.java_home.clone()),
        java_version: Some(java_version),
        in_memory_only: true,
        ..LspConfig::default()
    };
    let server = LspServer::with_classpath(options, Arc::clone(&classpath), config);
    LSP_SESSION.with(|cell| {
        *cell.borrow_mut() = Some(LspSession {
            java_version,
            java_home: paths.java_home,
            classpath,
            server,
        });
    });
    Ok(())
}

/// Process a single LSP JSON-RPC 2.0 message against the active in-memory session and return a
/// JSON array of outgoing responses and notifications.
#[must_use]
pub fn lsp_handle_message(message: &str) -> String {
    let outgoing = LSP_SESSION.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else {
            return vec![OutgoingMessage::Response(RpcResponse::err(
                None,
                error_codes::INTERNAL_ERROR,
                "LSP session is busy",
            ))];
        };
        let Some(session) = slot.as_mut() else {
            return vec![OutgoingMessage::Response(RpcResponse::err(
                None,
                error_codes::SERVER_NOT_INITIALIZED,
                "LSP session not initialized; call lsp_init first",
            ))];
        };
        session.server.handle_raw(message)
    });
    serde_json::to_string(&outgoing).unwrap_or_else(|_| "[]".to_string())
}

/// Drops any cached VM sessions before process teardown.
///
/// On Windows, `ExitProcess` terminates background OS threads (such as the GC
/// collector thread) before running `thread_local!` destructors, causing
/// `JoinHandle::join()` during `VM::drop` to panic if sessions remain in TLS
/// when `main` returns.
pub fn shutdown() {
    let compiler = COMPILER.with(|cell| {
        let mut slot = cell.try_borrow_mut().ok()?;
        slot.take()
    });
    let ristretto_compiler = RISTRETTO_COMPILER.with(|cell| {
        let mut slot = cell.try_borrow_mut().ok()?;
        slot.take()
    });
    let shell = SHELL.with(|cell| {
        let mut slot = cell.try_borrow_mut().ok()?;
        slot.take()
    });
    let lsp = LSP_SESSION.with(|cell| {
        let mut slot = cell.try_borrow_mut().ok()?;
        slot.take()
    });
    drop(compiler);
    drop(ristretto_compiler);
    drop(shell);
    drop(lsp);
}

async fn new_shell(
    request: &Request,
    paths: &RuntimePaths,
) -> Result<ShellSession, Box<dyn std::error::Error>> {
    let output_id = Arc::new(AtomicU32::new(request.id));
    let written = Arc::new(AtomicUsize::new(0));
    let config = configuration(&output_id, &written, paths)
        // Set this before VM initialization, when older JDKs cache reflection settings.
        .add_system_property("sun.reflect.inflationThreshold", "2147483647")
        .class_path(ClassPath::from(&[paths
            .java_home
            .join("browser-jshell.jar")]))
        .build()?;
    Ok(ShellSession {
        vm: VM::new(config).await?,
        version: request.java_version,
        id: output_id,
        written,
    })
}

async fn shell_call(
    session: &ShellSession,
    method: &str,
    source: &str,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let value = session
        .vm
        .try_invoke("BrowserJShell", method, &[source])
        .await
        // Preserve any throwable while this session still owns its heap.
        .map_err(|error| error.to_string())?;
    Ok(serde_json::from_str(&value.as_string()?)?)
}

async fn execute_jshell(
    request: &Request,
    paths: &RuntimePaths,
) -> Result<(), Box<dyn std::error::Error>> {
    if request.java_version < JAVA_11.java() {
        return Err("JShell requires Java 11 or newer in this playground".into());
    }
    let id = request.id;
    emit(&json!({"id": id, "type": "phase", "phase": "evaluating"}))?;
    let previous = SHELL.with(|cell| cell.borrow_mut().take());
    let mut session = match previous {
        Some(session) if session.version == request.java_version => session,
        _ => new_shell(request, paths).await?,
    };
    session.id.store(id, Ordering::Relaxed);
    session.written.store(0, Ordering::Relaxed);
    let result = match request.operation {
        ShellOperation::Input => {
            session
                .vm
                .try_invoke(
                    "BrowserJShell",
                    "input(Ljava/lang/String;)Ljava/lang/String;",
                    std::slice::from_ref(&request.source),
                )
                .await
        }
        ShellOperation::Complete => {
            session
                .vm
                .try_invoke(
                    "BrowserJShell",
                    "complete(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                    &[request.source.clone(), request.cursor.to_string()],
                )
                .await
        }
        ShellOperation::Cancel => {
            session
                .vm
                .try_invoke(
                    "BrowserJShell",
                    "cancel()Ljava/lang/String;",
                    &[] as &[ristretto_vm::Value],
                )
                .await
        }
    };
    match result {
        Ok(value) => {
            let mut event: serde_json::Value = serde_json::from_str(&value.as_string()?)?;
            if let Some(reload) = event.get("reload") {
                let reload: Reload = serde_json::from_value(reload.clone())?;
                drop(session);
                session = new_shell(request, paths).await?;
                event = shell_call(
                    &session,
                    "beginReload(Ljava/lang/String;)Ljava/lang/String;",
                    &reload.feedback,
                )
                .await?;
                for entry in reload.entries {
                    let method = if entry.drop {
                        "dropSource(Ljava/lang/String;)Ljava/lang/String;"
                    } else {
                        "input(Ljava/lang/String;)Ljava/lang/String;"
                    };
                    event = shell_call(&session, method, &entry.source).await?;
                }
            }
            let object = event.as_object_mut().ok_or("Invalid JShell response")?;
            let closed = object.get("closed").and_then(serde_json::Value::as_bool) == Some(true)
                || object.get("reset").and_then(serde_json::Value::as_bool) == Some(true);
            object.insert("id".to_string(), json!(id));
            emit(&event)?;
            if !closed {
                SHELL.with(|cell| *cell.borrow_mut() = Some(session));
            }
        }
        Err(error) => {
            return report_vm_error(id, &session.vm, error).await;
        }
    }
    Ok(())
}

#[cfg(any(test, target_family = "wasm"))]
mod host_turn;

#[cfg(target_family = "wasm")]
#[expect(
    unsafe_code,
    reason = "wit-bindgen generates the canonical component ABI exports"
)]
#[expect(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen lifts canonical ABI strings with capacity equal to their length"
)]
#[expect(
    clippy::mem_forget,
    reason = "wit-bindgen transfers canonical ABI return buffers to post-return cleanup via mem::forget"
)]
mod component {
    wit_bindgen::generate!({
        path: ["../../ristretto_vm/wit", "wit"],
        world: "ristretto:playground/playground",
        generate_all,
    });
    use super::wasm_state::WasmGlobal;
    use std::cell::RefCell;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::OnceLock;

    #[derive(Debug)]
    struct WitWasmJitHost;

    impl ristretto_vm::WasmJitHost for WitWasmJitHost {
        fn compile_module(&self, wasm_bytes: &[u8]) -> Result<u32, String> {
            ristretto::jit::compiler::compile(wasm_bytes)
        }

        fn release_slot(&self, slot: u32) {
            ristretto::jit::compiler::release(slot);
        }
    }

    pub(super) fn wasm_jit_host() -> std::sync::Arc<dyn ristretto_vm::WasmJitHost> {
        std::sync::Arc::new(WitWasmJitHost)
    }

    type RequestFuture = Pin<Box<dyn Future<Output = ()>>>;
    struct Engine;
    static REQUEST: WasmGlobal<RefCell<Option<RequestFuture>>> =
        WasmGlobal::new(RefCell::new(None));
    static RUNTIME: OnceLock<Result<tokio::runtime::Runtime, std::io::Error>> = OnceLock::new();

    fn with_runtime<R>(f: impl FnOnce(&Result<tokio::runtime::Runtime, std::io::Error>) -> R) -> R {
        f(RUNTIME.get_or_init(super::host_turn::runtime))
    }

    impl Guest for Engine {
        fn start_request(request: String) -> bool {
            REQUEST.with(|slot| {
                let Ok(mut slot) = slot.try_borrow_mut() else {
                    return false;
                };
                if slot.is_some() {
                    return false;
                }
                *slot = Some(Box::pin(async move {
                    super::handle_request(request.as_bytes()).await;
                }));
                true
            })
        }

        fn poll_request() -> bool {
            REQUEST.with(|slot| {
                let Ok(mut slot) = slot.try_borrow_mut() else {
                    return false;
                };
                let Some(request) = slot.as_mut() else {
                    return true;
                };
                let finished = with_runtime(|runtime| match runtime {
                    Ok(runtime) => super::host_turn::drive(runtime, request.as_mut()).is_ready(),
                    Err(error) => {
                        let _result = super::emit(
                            &serde_json::json!({"id": 0, "type": "error", "message": error.to_string()}),
                        );
                        true
                    }
                });
                if finished {
                    *slot = None;
                }
                finished
            })
        }

        fn execute(request: String) {
            REQUEST.with(|slot| {
                // The original blocking export remains available to synchronous hosts.
                let Ok(pending) = slot.try_borrow_mut() else {
                    report_busy(&request);
                    return;
                };
                if pending.is_some() {
                    report_busy(&request);
                    return;
                }
                with_runtime(|runtime| match runtime {
                    Ok(runtime) => runtime.block_on(super::handle_request(request.as_bytes())),
                    Err(error) => {
                        let _result = super::emit(
                            &serde_json::json!({"id": 0, "type": "error", "message": error.to_string()}),
                        );
                    }
                });
            });
        }

        fn lsp_init(java_version: u16) -> String {
            match super::lsp_init(java_version) {
                Ok(()) => String::new(),
                Err(message) => message,
            }
        }

        fn lsp_message(message: String) -> String {
            super::lsp_handle_message(&message)
        }

        fn gui_stage_file(path: String, data: Vec<u8>) -> String {
            match super::gui::stage_file(&path, &data) {
                Ok(()) => String::new(),
                Err(message) => message,
            }
        }

        fn gui_start(request: String) -> String {
            match super::gui::start_gui(&request) {
                Ok(()) => String::new(),
                Err(message) => message,
            }
        }

        fn gui_poll() -> String {
            with_runtime(|runtime| match runtime {
                Ok(runtime) => super::gui::poll_gui(runtime),
                Err(error) => serde_json::json!({
                    "running": false,
                    "error": error.to_string(),
                    "windows": [],
                    "console": [],
                    "hostRequests": [],
                })
                .to_string(),
            })
        }

        fn gui_push_event(event_json: String) {
            super::gui::push_event_json(&event_json);
        }

        fn gui_take_frames() -> Vec<GuiFrame> {
            super::gui::take_frames()
                .into_iter()
                .map(|f| GuiFrame {
                    window: f.window.0,
                    window_width: f.window_width,
                    window_height: f.window_height,
                    x: f.dirty_rect.x,
                    y: f.dirty_rect.y,
                    width: f.dirty_rect.width,
                    height: f.dirty_rect.height,
                    rgba: f.rgba,
                })
                .collect()
        }

        fn gui_take_audio() -> Vec<GuiAudio> {
            super::gui::take_audio()
                .into_iter()
                .filter_map(|chunk| match chunk {
                    ristretto_gui::AudioChunk::Pcm {
                        sample_rate,
                        channels,
                        samples,
                        ..
                    } => Some(GuiAudio {
                        kind: "pcm".to_string(),
                        sample_rate,
                        channels,
                        pcm: samples,
                        midi: Vec::new(),
                    }),
                    ristretto_gui::AudioChunk::Midi { message } => Some(GuiAudio {
                        kind: "midi".to_string(),
                        sample_rate: 0,
                        channels: 0,
                        pcm: Vec::new(),
                        midi: message,
                    }),
                    ristretto_gui::AudioChunk::CloseStream { .. } => None,
                })
                .collect()
        }

        fn gui_stop() {
            super::gui::stop_gui();
        }
    }
    fn report_busy(request: &str) {
        let id = serde_json::from_str::<super::Request>(request).map_or(0, |r| r.id);
        let _result = super::emit(
            &serde_json::json!({"id": id, "type": "error", "message": "A Java request is already running."}),
        );
    }

    export!(Engine);
}

#[cfg(all(test, not(target_family = "wasm")))]
mod lsp_tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "unit test asserts LSP protocol responses"
    )]
    async fn lsp_session_handles_initialize_diagnostics_hover_and_formatting()
    -> Result<(), Box<dyn std::error::Error>> {
        let (java_home, _, _) = ristretto_classloader::runtime::default_class_loader().await?;
        let paths = RuntimePaths {
            java_home,
            workspace: PathBuf::from("/workspace"),
            languages: PathBuf::from("/languages"),
        };
        lsp_init_with_paths(25, paths).map_err(io::Error::other)?;

        let init_raw = lsp_handle_message(
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "capabilities": {} }
            })
            .to_string(),
        );
        let init_msgs: Vec<serde_json::Value> = serde_json::from_str(&init_raw)?;
        assert_eq!(init_msgs.len(), 1);
        assert_eq!(
            init_msgs
                .first()
                .and_then(|m| m.pointer("/result/capabilities/hoverProvider"))
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );

        let open_raw = lsp_handle_message(
            &json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {
                    "textDocument": {
                        "uri": "file:///workspace/Main.java",
                        "languageId": "java",
                        "version": 1,
                        "text": "void main(){int x=1+2;}"
                    }
                }
            })
            .to_string(),
        );
        let open_msgs: Vec<serde_json::Value> = serde_json::from_str(&open_raw)?;
        assert!(
            open_msgs
                .iter()
                .any(|m| m.get("method").and_then(serde_json::Value::as_str)
                    == Some("textDocument/publishDiagnostics"))
        );

        let fmt_raw = lsp_handle_message(
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/formatting",
                "params": {
                    "textDocument": { "uri": "file:///workspace/Main.java" },
                    "options": { "tabSize": 4, "insertSpaces": true }
                }
            })
            .to_string(),
        );
        let fmt_msgs: Vec<serde_json::Value> = serde_json::from_str(&fmt_raw)?;
        let formatted = fmt_msgs
            .first()
            .and_then(|m| m.pointer("/result/0/newText"))
            .and_then(serde_json::Value::as_str)
            .ok_or("missing formatted text")?;
        assert!(formatted.contains("int x = 1 + 2;"));

        shutdown();
        Ok(())
    }

    #[test]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "unit test asserts LSP error responses"
    )]
    fn lsp_handle_message_reports_uninitialized_and_busy_sessions()
    -> Result<(), Box<dyn std::error::Error>> {
        shutdown();

        let uninit_raw = lsp_handle_message(
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "capabilities": {} }
            })
            .to_string(),
        );
        let uninit_msgs: Vec<serde_json::Value> = serde_json::from_str(&uninit_raw)?;
        assert_eq!(uninit_msgs.len(), 1);
        assert_eq!(
            uninit_msgs
                .first()
                .and_then(|m| m.pointer("/error/code"))
                .and_then(serde_json::Value::as_i64),
            Some(i64::from(error_codes::SERVER_NOT_INITIALIZED))
        );
        assert_eq!(
            uninit_msgs
                .first()
                .and_then(|m| m.pointer("/error/message"))
                .and_then(serde_json::Value::as_str),
            Some("LSP session not initialized; call lsp_init first")
        );

        let busy_raw = LSP_SESSION.with(|cell| {
            let _borrow = cell.borrow();
            lsp_handle_message("{}")
        });
        let busy_msgs: Vec<serde_json::Value> = serde_json::from_str(&busy_raw)?;
        assert_eq!(busy_msgs.len(), 1);
        assert_eq!(
            busy_msgs
                .first()
                .and_then(|m| m.pointer("/error/code"))
                .and_then(serde_json::Value::as_i64),
            Some(i64::from(error_codes::INTERNAL_ERROR))
        );
        assert_eq!(
            busy_msgs
                .first()
                .and_then(|m| m.pointer("/error/message"))
                .and_then(serde_json::Value::as_str),
            Some("LSP session is busy")
        );

        shutdown();
        Ok(())
    }

    #[test]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "unit test asserts LSP initialization and classpath reuse"
    )]
    fn lsp_init_validates_version_reuses_classpath_and_handles_reinit()
    -> Result<(), Box<dyn std::error::Error>> {
        shutdown();

        let unsupported = lsp_init(99)
            .err()
            .ok_or("expected unsupported Java version error")?;
        assert!(unsupported.contains("Unsupported Java version"));

        lsp_init(25).map_err(io::Error::other)?;
        shutdown();

        let dir = tempfile::tempdir()?;
        let broken_home = dir.path().join("broken-jdk");
        std::fs::create_dir_all(broken_home.join("lib"))?;
        std::fs::write(broken_home.join("lib").join("modules"), b"not-a-jimage")?;
        let broken_paths = RuntimePaths {
            java_home: broken_home,
            workspace: PathBuf::from("/workspace"),
            languages: PathBuf::from("/languages"),
        };
        assert!(lsp_init_with_paths(25, broken_paths).is_err());

        let primary_home = dir.path().join("jdk-primary");
        let secondary_home = dir.path().join("jdk-secondary");
        let make_paths = |java_home: PathBuf| RuntimePaths {
            java_home,
            workspace: PathBuf::from("/workspace"),
            languages: PathBuf::from("/languages"),
        };
        let active_classpath = || {
            LSP_SESSION.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .map(|session| Arc::clone(&session.classpath))
            })
        };

        lsp_init_with_paths(25, make_paths(primary_home.clone())).map_err(io::Error::other)?;
        let cp_initial = active_classpath().ok_or("missing initial session")?;

        lsp_init_with_paths(25, make_paths(primary_home.clone())).map_err(io::Error::other)?;
        let cp_reused = active_classpath().ok_or("missing reused session")?;
        assert!(Arc::ptr_eq(&cp_initial, &cp_reused));

        lsp_init_with_paths(21, make_paths(primary_home.clone())).map_err(io::Error::other)?;
        let cp_java21 = active_classpath().ok_or("missing java 21 session")?;
        assert!(!Arc::ptr_eq(&cp_initial, &cp_java21));

        lsp_init_with_paths(21, make_paths(secondary_home)).map_err(io::Error::other)?;
        let cp_secondary = active_classpath().ok_or("missing secondary home session")?;
        assert!(!Arc::ptr_eq(&cp_java21, &cp_secondary));

        let parse_err_raw = lsp_handle_message("{invalid json");
        let parse_err_msgs: Vec<serde_json::Value> = serde_json::from_str(&parse_err_raw)?;
        assert_eq!(
            parse_err_msgs
                .first()
                .and_then(|m| m.pointer("/error/code"))
                .and_then(serde_json::Value::as_i64),
            Some(i64::from(error_codes::PARSE_ERROR))
        );

        shutdown();
        let after_shutdown = lsp_handle_message("{}");
        let after_msgs: Vec<serde_json::Value> = serde_json::from_str(&after_shutdown)?;
        assert_eq!(
            after_msgs
                .first()
                .and_then(|m| m.pointer("/error/code"))
                .and_then(serde_json::Value::as_i64),
            Some(i64::from(error_codes::SERVER_NOT_INITIALIZED))
        );

        lsp_init_with_paths(17, make_paths(primary_home)).map_err(io::Error::other)?;
        shutdown();
        Ok(())
    }
}
