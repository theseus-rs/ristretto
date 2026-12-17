//! Integration tests for the native `ristretto-lsp` stdio CLI and Maven project discovery.

#![cfg(all(feature = "cli", not(target_family = "wasm")))]

use ristretto_lsp::jsonrpc::{read_framed_message, write_framed_raw};
use ristretto_lsp::{LspConfig, project};
use serde_json::{Value, json};
use std::io::{BufReader, BufWriter};
use std::process::{Command, Stdio};

#[test]
fn test_maven_pom_project_discovery_offline() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src_dir = dir.path().join("src/main/java/demo");
    std::fs::create_dir_all(&src_dir).expect("mkdir");
    std::fs::write(
        dir.path().join("pom.xml"),
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>demo</groupId>
  <artifactId>app</artifactId>
  <version>1.0.0</version>
  <properties>
    <maven.compiler.release>21</maven.compiler.release>
  </properties>
</project>
"#,
    )
    .expect("write pom");
    std::fs::write(
        src_dir.join("App.java"),
        "package demo;\npublic class App {}\n",
    )
    .expect("write App.java");

    let discovered =
        project::discover_workspace(&[dir.path().to_path_buf()], &LspConfig::default());
    assert_eq!(
        discovered.java_version,
        Some(ristretto_compiler::SourceVersion::Java21)
    );
    assert!(
        discovered
            .source_files
            .iter()
            .any(|(p, _)| p.ends_with("App.java"))
    );

    // Reject path-traversal Maven coordinates.
    assert!(project::m2_jar_path(dir.path(), "com.example", "demo", "1.0.0", None).is_some());
    assert!(project::m2_jar_path(dir.path(), "com..evil", "demo", "1.0.0", None).is_none());
    assert!(project::m2_jar_path(dir.path(), "com.example", "../evil", "1.0.0", None).is_none());
    assert!(project::m2_jar_path(dir.path(), "com.example", "demo", "..", None).is_none());

    // Cyclic `<modules>` must terminate cleanly without stack overflow.
    let cyclic = tempfile::tempdir().expect("cyclic tempdir");
    let sub = cyclic.path().join("child");
    std::fs::create_dir_all(&sub).expect("mkdir child");
    std::fs::write(
        cyclic.path().join("pom.xml"),
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>demo</groupId>
  <artifactId>parent</artifactId>
  <version>1.0.0</version>
  <modules><module>child</module></modules>
</project>
"#,
    )
    .expect("write parent");
    std::fs::write(
        sub.join("pom.xml"),
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>demo</groupId>
  <artifactId>child</artifactId>
  <version>1.0.0</version>
  <modules><module>..</module></modules>
</project>
"#,
    )
    .expect("write child");
    let _ = project::discover_workspace(&[cyclic.path().to_path_buf()], &LspConfig::default());
}

#[test]
fn test_cli_stdio_roundtrip() {
    let bin = env!("CARGO_BIN_EXE_ristretto-lsp");
    let mut child = Command::new(bin)
        .arg("--stdio")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn ristretto-lsp");

    let mut stdin = BufWriter::new(child.stdin.take().expect("stdin"));
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));

    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "capabilities": {} },
    })
    .to_string();
    write_framed_raw(&mut stdin, &init).expect("write init");

    let raw_init = read_framed_message(&mut stdout)
        .expect("read init")
        .expect("some init");
    let init_resp: Value = serde_json::from_str(&raw_init).expect("parse init");
    assert_eq!(init_resp.get("id"), Some(&json!(1)));
    assert_eq!(
        init_resp
            .get("result")
            .and_then(|r| r.get("serverInfo"))
            .and_then(|s| s.get("name"))
            .and_then(Value::as_str),
        Some("ristretto-lsp")
    );

    let initialized = json!({
        "jsonrpc": "2.0",
        "method": "initialized",
        "params": {},
    })
    .to_string();
    write_framed_raw(&mut stdin, &initialized).expect("write initialized");

    let shut = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "shutdown",
        "params": null,
    })
    .to_string();
    write_framed_raw(&mut stdin, &shut).expect("write shutdown");
    let raw_shut = read_framed_message(&mut stdout)
        .expect("read shutdown")
        .expect("some shutdown");
    let shut_resp: Value = serde_json::from_str(&raw_shut).expect("parse shutdown");
    assert_eq!(shut_resp.get("id"), Some(&json!(2)));

    let exit = json!({
        "jsonrpc": "2.0",
        "method": "exit",
        "params": null,
    })
    .to_string();
    write_framed_raw(&mut stdin, &exit).expect("write exit");
    drop(stdin);

    let status = child.wait().expect("wait");
    assert!(status.success(), "expected exit 0, got {status}");
}
