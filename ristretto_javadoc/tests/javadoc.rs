//! Integration tests for the `ristretto_javadoc` Rust library API and `OpenJDK` 25 differential
//! parity checks.

#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions inside Result-returning async tests"
)]

use ristretto_classfile::JAVA_25;
use ristretto_classloader::{JAVA_8_VERSION, runtime};
use ristretto_javadoc::{
    ConfigurationBuilder, Javadoc, JavadocError, JavadocOptions, Visibility, apply_vm_options,
    split_vm_options,
};
use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tokio::sync::Mutex;
use walkdir::WalkDir;

#[derive(Clone, Debug, Default)]
struct SharedBuffer {
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl SharedBuffer {
    fn new() -> Self {
        Self::default()
    }

    async fn take_string(&self) -> String {
        let mut guard = self.bytes.lock().await;
        let text = String::from_utf8_lossy(&guard).into_owned();
        guard.clear();
        text
    }
}

impl Write for SharedBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Ok(mut guard) = self.bytes.try_lock() {
            guard.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg_attr(
    all(
        target_endian = "little",
        not(target_os = "dragonfly"),
        not(any(target_arch = "mips", target_arch = "mips64"))
    ),
    tokio::test(flavor = "multi_thread", worker_threads = 2)
)]
#[cfg_attr(
    any(
        target_endian = "big",
        target_os = "dragonfly",
        target_arch = "mips",
        target_arch = "mips64"
    ),
    tokio::test
)]
async fn legacy_doclet_generates_the_same_class_page_as_jdk8() -> Result<(), Box<dyn Error>> {
    let (jdk, _, _) = runtime::version_class_loader(JAVA_8_VERSION).await?;
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("Legacy.java");
    fs::write(
        &source,
        "/** A legacy class. */ public class Legacy { /** @return the answer */ public int answer() { return 42; } }",
    )?;
    let reference = dir.path().join("reference");
    let actual = dir.path().join("actual");
    let options = ["-quiet", "-notimestamp", "-d"];
    let output = Command::new(jdk.join("bin/javadoc"))
        .args(options)
        .arg(&reference)
        .arg(&source)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config = ConfigurationBuilder::new()
        .java_version(JAVA_8_VERSION)
        .build()?;
    let tool = Javadoc::new(config).await?;
    assert_eq!(tool.java_major_version(), 8);
    let mut args: Vec<_> = options.iter().map(std::ffi::OsStr::new).collect();
    args.extend([actual.as_os_str(), source.as_os_str()]);
    tool.generate(&args).await?;
    tool.shutdown().await?;
    let expected = fs::read_to_string(reference.join("Legacy.html"))?;
    assert!(expected.contains("A legacy class."));
    assert!(expected.contains("answer"));
    assert_eq!(fs::read_to_string(actual.join("Legacy.html"))?, expected);
    Ok(())
}

fn write_sample_project(source_root: &Path) -> Result<PathBuf, Box<dyn Error>> {
    let package_dir = source_root.join("com").join("example").join("geometry");
    fs::create_dir_all(&package_dir)?;

    fs::write(
        package_dir.join("package-info.java"),
        "/**\n * Core geometric primitives and shapes.\n *\n * @since 1.0\n */\npackage com.example.geometry;\n",
    )?;

    fs::write(
        package_dir.join("Shape.java"),
        "package com.example.geometry;

/**
 * A geometric shape with a computable area.
 *
 * @since 1.0
 */
public sealed interface Shape permits Circle, Rectangle {
    /**
     * Compute the area of this shape.
     *
     * @return the non-negative area
     */
    double area();
}
",
    )?;

    fs::write(
        package_dir.join("Circle.java"),
        r#"package com.example.geometry;

/**
 * An immutable circle defined by its radius.
 *
 * @param radius the circle radius, must be non-negative
 * @author Jane Doe
 * @version 2.0
 * @since 1.0
 */
public record Circle(double radius) implements Shape {
    /**
     * Create a circle after validating the radius.
     *
     * @param radius the circle radius
     * @throws IllegalArgumentException if {@code radius} is negative
     */
    public Circle {
        if (radius < 0) {
            throw new IllegalArgumentException("radius must be non-negative");
        }
    }

    @Override
    public double area() {
        return Math.PI * radius * radius;
    }

    /**
     * Compute the legacy diameter.
     *
     * @return twice the radius
     * @deprecated Use {@link #radius()} multiplied by 2 instead.
     */
    @Deprecated(since = "1.5")
    public double legacyDiameter() {
        return 2.0 * radius;
    }
}
"#,
    )?;

    let rectangle_path = package_dir.join("Rectangle.java");
    fs::write(
        &rectangle_path,
        "package com.example.geometry;

import java.util.List;

/**
 * A generic-friendly rectangle implementation.
 *
 * @param <T> metadata tag type
 * @since 1.0
 */
public final class Rectangle<T> implements Shape {
    private final double width;
    private final double height;
    private final T tag;

    /**
     * Construct a rectangle.
     *
     * @param width the width
     * @param height the height
     * @param tag optional metadata tag
     */
    public Rectangle(double width, double height, T tag) {
        this.width = width;
        this.height = height;
        this.tag = tag;
    }

    @Override
    public double area() {
        return computeAreaInternal();
    }

    /**
     * Return a singleton list containing the metadata tag.
     *
     * @return immutable list with {@code tag}
     */
    public List<T> tags() {
        return List.of(tag);
    }

    /**
     * Internal helper used to verify private visibility filtering.
     *
     * @return product of width and height
     */
    private double computeAreaInternal() {
        return width * height;
    }
}
",
    )?;

    Ok(rectangle_path)
}

fn collect_relative_files(root: &Path) -> Result<BTreeSet<String>, Box<dyn Error>> {
    let mut files = BTreeSet::new();
    for entry in WalkDir::new(root) {
        let entry = entry?;
        if !entry.file_type().is_dir() {
            let relative = entry.path().strip_prefix(root)?;
            let normalized = relative.to_string_lossy().replace('\\', "/");
            files.insert(normalized);
        }
    }
    Ok(files)
}

fn assert_geometry_html_docs(out_dir: &Path) -> Result<(String, String), Box<dyn Error>> {
    for required in [
        "index.html",
        "allclasses-index.html",
        "allpackages-index.html",
        "overview-tree.html",
        "deprecated-list.html",
        "index-all.html",
        "help-doc.html",
        "search.html",
        "type-search-index.js",
        "member-search-index.js",
        "package-search-index.js",
        "com/example/geometry/Shape.html",
        "com/example/geometry/Circle.html",
        "com/example/geometry/Rectangle.html",
        "com/example/geometry/package-summary.html",
        "com/example/geometry/package-tree.html",
        "resource-files/stylesheet.css",
        "resource-files/fonts/dejavu.css",
        "script-files/search.js",
    ] {
        assert!(
            out_dir.join(required).is_file(),
            "expected generated file {required}"
        );
    }

    let circle_html = fs::read_to_string(out_dir.join("com/example/geometry/Circle.html"))?;
    assert!(circle_html.contains("An immutable circle defined by its radius."));
    assert!(circle_html.contains("Jane Doe"));
    assert!(circle_html.contains("2.0"));
    assert!(circle_html.contains("IllegalArgumentException"));
    assert!(circle_html.contains("legacyDiameter"));
    assert!(circle_html.contains("Deprecated"));
    assert!(circle_html.contains("Geometry Header"));

    let shape_html = fs::read_to_string(out_dir.join("com/example/geometry/Shape.html"))?;
    assert!(shape_html.contains("sealed interface"));
    assert!(shape_html.contains("Circle"));
    assert!(shape_html.contains("Rectangle"));
    assert!(shape_html.contains("computable area"));

    let rectangle_html = fs::read_to_string(out_dir.join("com/example/geometry/Rectangle.html"))?;
    assert!(rectangle_html.contains("metadata tag type"));
    assert!(rectangle_html.contains("tags()"));
    assert!(
        !rectangle_html.contains("computeAreaInternal"),
        "private method must not appear under -protected visibility"
    );

    let package_summary =
        fs::read_to_string(out_dir.join("com/example/geometry/package-summary.html"))?;
    assert!(package_summary.contains("Core geometric primitives and shapes."));

    let type_index = fs::read_to_string(out_dir.join("type-search-index.js"))?;
    assert!(type_index.contains("Shape"));
    assert!(type_index.contains("Circle"));
    assert!(type_index.contains("Rectangle"));

    let member_index = fs::read_to_string(out_dir.join("member-search-index.js"))?;
    assert!(member_index.contains("area"));
    assert!(member_index.contains("legacyDiameter"));
    assert!(member_index.contains("tags"));

    Ok((type_index, member_index))
}

fn local_openjdk_25_javadoc() -> Option<PathBuf> {
    ristretto_test_util::jdk::find_openjdk_25_tool("javadoc")
}

#[tokio::test]
async fn test_generate_html_docs_reuse_and_openjdk_parity() -> Result<(), Box<dyn Error>> {
    let temp_dir = tempfile::tempdir()?;
    let source_root = temp_dir.path().join("src");
    let out_dir = temp_dir.path().join("docs");
    let private_out_dir = temp_dir.path().join("docs-private");
    let rectangle_path = write_sample_project(&source_root)?;

    let builder = ConfigurationBuilder::new();
    let javadoc = Javadoc::new(builder.build()?).await?;
    assert!(javadoc.java_major_version() >= JAVA_25.java());

    let options = JavadocOptions::new()
        .output_directory(&out_dir)
        .source_path(&source_root)
        .visibility(Visibility::Protected)
        .doc_title("Example Geometry API")
        .window_title("Geometry Docs")
        .header("Geometry Header")
        .author(true)
        .version(true)
        .doclint("all")
        .package("com.example.geometry");

    javadoc.generate_with_options(&options).await?;
    let (type_index, member_index) = assert_geometry_html_docs(&out_dir)?;

    // Reuse the same Javadoc instance for a second invocation with -private visibility.
    let private_args = [
        "-d".into(),
        private_out_dir.as_os_str().to_os_string(),
        "-sourcepath".into(),
        source_root.as_os_str().to_os_string(),
        "-private".into(),
        "-quiet".into(),
        rectangle_path.as_os_str().to_os_string(),
    ];
    javadoc.generate(&private_args).await?;

    let private_rectangle_html =
        fs::read_to_string(private_out_dir.join("com/example/geometry/Rectangle.html"))?;
    assert!(
        private_rectangle_html.contains("computeAreaInternal"),
        "private method must appear under -private visibility"
    );

    // Differential parity against local OpenJDK 25 javadoc when installed.
    if let Some(openjdk_javadoc) = local_openjdk_25_javadoc() {
        let jdk_out_dir = temp_dir.path().join("docs-jdk");
        let jdk_options = JavadocOptions::new()
            .output_directory(&jdk_out_dir)
            .source_path(&source_root)
            .visibility(Visibility::Protected)
            .doc_title("Example Geometry API")
            .window_title("Geometry Docs")
            .header("Geometry Header")
            .author(true)
            .version(true)
            .doclint("all")
            .package("com.example.geometry");
        let status = Command::new(&openjdk_javadoc)
            .args(jdk_options.to_arguments())
            .status()?;
        assert_eq!(Some(0), status.code(), "OpenJDK 25 javadoc must exit 0");

        let ristretto_files = collect_relative_files(&out_dir)?;
        let jdk_files = collect_relative_files(&jdk_out_dir)?;
        assert_eq!(
            jdk_files, ristretto_files,
            "Ristretto javadoc must generate the exact same file set as OpenJDK 25"
        );

        let jdk_type_index = fs::read_to_string(jdk_out_dir.join("type-search-index.js"))?;
        assert_eq!(jdk_type_index, type_index);

        let jdk_member_index = fs::read_to_string(jdk_out_dir.join("member-search-index.js"))?;
        assert_eq!(jdk_member_index, member_index);
    }

    javadoc.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn test_streams_exit_codes_and_vm_options() -> Result<(), Box<dyn Error>> {
    let stdout_buffer = SharedBuffer::new();
    let stderr_buffer = SharedBuffer::new();

    let parsed = split_vm_options(&["-J-Dristretto.javadoc.test=ok", "-J-Xmx256m", "--version"])?;
    assert_eq!(vec!["--version"], parsed.tool_arguments);

    let mut builder = ConfigurationBuilder::new()
        .stdout(Arc::new(Mutex::new(stdout_buffer.clone())))
        .stderr(Arc::new(Mutex::new(stderr_buffer.clone())));
    builder = apply_vm_options(builder, &parsed.vm_options)?;
    let javadoc = Javadoc::new(builder.build()?).await?;

    // --version exits 0 and writes version to captured stdout.
    javadoc.generate(&["--version"]).await?;
    let version_out = stdout_buffer.take_string().await;
    assert!(
        version_out.contains("javadoc"),
        "expected version in stdout, got: {version_out:?}"
    );
    let _ = stderr_buffer.take_string().await;

    // --help exits 0 and writes usage to captured stdout.
    javadoc.generate(&["--help"]).await?;
    let help_out = stdout_buffer.take_string().await;
    assert!(help_out.contains("Usage:"));
    assert!(help_out.contains("-d <directory>"));
    let _ = stderr_buffer.take_string().await;

    // Empty arguments return CommandError (exit code 2).
    let no_args_err = javadoc
        .generate(&[] as &[&str])
        .await
        .expect_err("empty arguments must fail with CommandError");
    assert!(matches!(no_args_err, JavadocError::CommandError));
    assert_eq!(2, no_args_err.exit_code());
    let no_args_output = format!(
        "{}{}",
        stdout_buffer.take_string().await,
        stderr_buffer.take_string().await
    );
    assert!(no_args_output.contains("No modules, packages or classes specified"));

    // Invalid option returns Error (exit code 1).
    let invalid_opt_err = javadoc
        .generate(&["--not-a-valid-javadoc-option"])
        .await
        .expect_err("unknown option must fail");
    assert!(matches!(invalid_opt_err, JavadocError::Error));
    assert_eq!(1, invalid_opt_err.exit_code());
    let invalid_opt_output = format!(
        "{}{}",
        stdout_buffer.take_string().await,
        stderr_buffer.take_string().await
    );
    assert!(invalid_opt_output.contains("invalid flag"));

    // Missing source file returns Error (exit code 1).
    let missing_err = javadoc
        .generate(&["/nonexistent/path/DoesNotExist.java"])
        .await
        .expect_err("missing source must fail");
    assert!(matches!(missing_err, JavadocError::Error));
    assert_eq!(1, missing_err.exit_code());
    let missing_output = format!(
        "{}{}",
        stdout_buffer.take_string().await,
        stderr_buffer.take_string().await
    );
    assert!(missing_output.contains("File not found"));

    // Doclint error in Java source returns Error (exit code 1).
    let temp_dir = tempfile::tempdir()?;
    let bad_doc = temp_dir.path().join("BrokenDoc.java");
    fs::write(
        &bad_doc,
        "/**\n * Broken doc.\n * @param nonexistent does not exist\n */\npublic class BrokenDoc {}\n",
    )?;
    let bad_doc_out = temp_dir.path().join("out");
    let bad_doc_options = JavadocOptions::new()
        .output_directory(&bad_doc_out)
        .doclint("all")
        .source_file(&bad_doc);
    let doc_err = javadoc
        .generate_with_options(&bad_doc_options)
        .await
        .expect_err("invalid @param with -Xdoclint:all must fail");
    assert!(matches!(doc_err, JavadocError::Error));
    assert_eq!(1, doc_err.exit_code());

    javadoc.shutdown().await?;
    Ok(())
}
