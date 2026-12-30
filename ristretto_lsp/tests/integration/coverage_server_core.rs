//! Comprehensive integration tests covering core `ristretto_lsp` modules:
//! `document`, `position`, `jsonrpc`, `transport`, `formatter`, `project`, `server`, and `main`.

#![expect(
    clippy::assert_is_empty,
    clippy::expect_used,
    reason = "integration tests"
)]

use lsp_types::{
    FormattingOptions, Position, PositionEncodingKind, Range, TextDocumentContentChangeEvent, Uri,
};
use ristretto_compiler::{
    ClassPathIndex, CompilerOptions, FileId, MemoryFileSystem, SourceFile, SourceVersion, TextRange,
};
use ristretto_lsp::document::normalize_path;
use ristretto_lsp::formatter::{format_document, format_range, format_source};
use ristretto_lsp::jsonrpc::{
    error_codes, read_framed_message, write_framed_message, write_framed_raw,
};
use ristretto_lsp::position::{
    lsp_range_to_text, offset_to_position, path_to_uri, position_to_offset, text_range_to_lsp,
    uri_to_path,
};
use ristretto_lsp::server::source_version_from_major;
use ristretto_lsp::{
    DiscoveredProject, DocumentStore, IncomingMessage, LspConfig, LspServer, OutgoingMessage,
    PositionEncoding, RequestId, RpcNotification, RpcResponse, project, transport,
};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Cursor, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::slice;
use std::str::FromStr;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// Minimal valid 22-byte empty ZIP/JAR End-of-Central-Directory record.
const EMPTY_ZIP: [u8; 22] = [
    0x50, 0x4B, 0x05, 0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];

const SHOWCASE_JAVA: &str = r#"/**
 *
 * Javadoc summary
   
   unstarred continuation
 */
public class Showcase {
    // Standalone line comment


    void empty() {}

    @Override
    @SuppressWarnings("all")
    public <T> T demo(
        T first,
        List<List<String>> nested,
        List<?> wild,
        List<? extends Number> ext,
        Map<?, String> pair
    ) {
        String tb = """
            line1

            line2
            """;
        /* block comment
           line two */ int afterComment = 1;
        Runnable r = () ->
            System.out.println(tb);
        var stream = nested
            .stream()
            .map(Object
                ::toString);
        int sum = 1 +
            2;
        int tern = sum > 0 ?
            1 : 2;
        if (sum > 0)
            sum++;
        else if (sum < 0)
            sum--;
        else
            sum = -1;
        for (int i = 0; i < 3; i++)
            sum += i;
        while (sum > 0)
            sum--;
        do {
            sum++;
        } while (sum < 1);
        return first;
    }
}
"#;

const OPS_JAVA: &str = r#"class Ops {
    int run(Object obj, boolean flag, int[] arr, String[] items) {
        int bits=~1;
        boolean neg=!flag;
        int i=0;
        ++i;
        --i;
        int a=1,b=2;
        int p=i++ +1;
        int q=i-- ==0?a:b;
        int u=-1+(+2);
        (i)++;
        arr[0]--;
        int c=(int)3.14;
        int[] nums=new int[]{1,2};
        for(String s:items) {}
        synchronized(this) {}
        try(var r=open()) {} catch(Exception e) {} finally {}
        int x=1;
        x<<=1;
        x>>=1;
        x>>>=1;
        x&=1;
        x|=1;
        x^=1;
        x+=1;
        x-=1;
        x*=2;
        x/=2;
        x%=2;
        int k=(1<<2)|(8>>1)|(16>>>1)^3&7;
        boolean ok=(x==1)&&(x!=2)||(x<=3)&&(x>=0);
        int inlineSw = switch(x) { case 1 -> 10; default -> 20; };
        switch(x) {
            case 1:
                x = 2;
                break;
            case 'a':
                x = 3;
                break;
            default:
                x = 4;
                break;
        }
        String pat = switch(obj) {
            case "hi" -> "h";
            case String s when(s.length()>0) -> s;
            default -> "";
        };
        return -x;
    }
}
"#;

const MULTI_MODULE_PARENT_POM: &str = r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>com.parent</groupId>
  <artifactId>root</artifactId>
  <version>3.0.0</version>
  <properties>
    <maven.compiler.release>not-valid</maven.compiler.release>
    <maven.compiler.source>${chained.ver}</maven.compiler.source>
    <chained.ver>${leaf.ver}</chained.ver>
    <leaf.ver>17</leaf.ver>
    <managed.ver>2.1.0</managed.ver>
    <dep.classifier>tests</dep.classifier>
  </properties>
  <build>
    <sourceDirectory>custom-src</sourceDirectory>
    <testSourceDirectory>custom-test</testSourceDirectory>
  </build>
  <dependencyManagement>
    <dependencies>
      <dependency>
        <groupId>com.managed</groupId>
        <artifactId>lib</artifactId>
        <version>${managed.ver}</version>
      </dependency>
    </dependencies>
  </dependencyManagement>
  <dependencies>
    <dependency>
      <groupId>com.skip</groupId>
      <artifactId>bom</artifactId>
      <version>1.0.0</version>
      <type>pom</type>
    </dependency>
    <dependency>
      <groupId>${project.groupId}</groupId>
      <artifactId>core</artifactId>
      <version>${project.version}</version>
      <type>jar</type>
      <classifier>${dep.classifier}</classifier>
    </dependency>
    <dependency>
      <groupId>com.unresolved</groupId>
      <artifactId>x</artifactId>
      <version>${unknown.prop}</version>
    </dependency>
    <dependency>
      <groupId>com.unclosed</groupId>
      <artifactId>y</artifactId>
      <version>${unclosed</version>
    </dependency>
    <dependency>
      <groupId>com.noversion</groupId>
      <artifactId>z</artifactId>
    </dependency>
  </dependencies>
  <modules>
    <module>sub</module>
    <module>missing-module</module>
  </modules>
</project>
"#;

const MULTI_MODULE_CHILD_POM: &str = r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <parent>
    <groupId>com.parent</groupId>
    <artifactId>root</artifactId>
    <version>3.0.0</version>
  </parent>
  <artifactId>sub</artifactId>
  <dependencies>
    <dependency>
      <groupId>${pom.groupId}</groupId>
      <artifactId>sibling</artifactId>
      <version>${pom.version}</version>
    </dependency>
    <dependency>
      <groupId>com.managed</groupId>
      <artifactId>lib</artifactId>
    </dependency>
  </dependencies>
</project>
"#;

const M2_TEST_POM: &str = r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>com.local</groupId>
  <artifactId>app</artifactId>
  <version>1.0.0</version>
  <dependencies>
    <dependency>
      <groupId>com.local</groupId>
      <artifactId>demo</artifactId>
      <version>1.0.0</version>
    </dependency>
    <dependency>
      <groupId>com.local</groupId>
      <artifactId>demo</artifactId>
      <version>1.0.0</version>
    </dependency>
    <dependency>
      <groupId>com.local</groupId>
      <artifactId>demo</artifactId>
      <version>1.0.0</version>
      <classifier>shaded</classifier>
    </dependency>
    <dependency>
      <groupId>com.missing</groupId>
      <artifactId>absent</artifactId>
      <version>9.9.9</version>
    </dependency>
  </dependencies>
</project>
"#;

fn fast_options() -> CompilerOptions {
    CompilerOptions {
        no_system: true,
        use_default_class_path: false,
        ..CompilerOptions::default()
    }
}

fn make_fast_server() -> LspServer {
    LspServer::new(
        fast_options(),
        Arc::new(MemoryFileSystem::new()),
        LspConfig {
            in_memory_only: true,
            ..LspConfig::default()
        },
    )
    .expect("create fast server")
}

fn send_request(server: &mut LspServer, id: i64, method: &str, params: &Value) -> RpcResponse {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
    .to_string();
    server
        .handle_raw(&payload)
        .into_iter()
        .find_map(|m| match m {
            OutgoingMessage::Response(r) => Some(r),
            OutgoingMessage::Notification(_) => None,
        })
        .expect("expected JSON-RPC response")
}

fn send_notification(server: &mut LspServer, method: &str, params: &Value) -> Vec<OutgoingMessage> {
    let payload = json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    })
    .to_string();
    server.handle_raw(&payload)
}

fn init_server(server: &mut LspServer) {
    let resp = send_request(server, 1, "initialize", &json!({ "capabilities": {} }));
    assert!(resp.error.is_none(), "initialize failed: {resp:?}");
    let _ = send_notification(server, "initialized", &json!({}));
}

fn open_doc(server: &mut LspServer, uri: &str, version: i32, text: &str) -> Vec<OutgoingMessage> {
    send_notification(
        server,
        "textDocument/didOpen",
        &json!({
            "textDocument": {
                "uri": uri,
                "languageId": "java",
                "version": version,
                "text": text,
            }
        }),
    )
}

fn default_fmt_opts() -> FormattingOptions {
    FormattingOptions {
        tab_size: 4,
        insert_spaces: true,
        trim_trailing_whitespace: Some(true),
        insert_final_newline: Some(true),
        trim_final_newlines: Some(true),
        ..FormattingOptions::default()
    }
}

fn pick_ephemeral_addr() -> SocketAddr {
    let probe = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    probe.local_addr().expect("ephemeral local addr")
}

fn connect_with_retry(addr: SocketAddr) -> TcpStream {
    for _ in 0..200 {
        if let Ok(stream) = TcpStream::connect(addr) {
            return stream;
        }
        thread::sleep(Duration::from_millis(10));
    }
    TcpStream::connect(addr).expect("connect to tcp lsp server")
}

fn run_framed_handshake<R: BufRead, W: Write>(reader: &mut R, writer: &mut W) {
    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "capabilities": {} },
    })
    .to_string();
    write_framed_raw(writer, &init).expect("write initialize");
    let raw_init = read_framed_message(reader)
        .expect("read initialize")
        .expect("initialize frame");
    let init_val: Value = serde_json::from_str(&raw_init).expect("parse initialize");
    assert_eq!(init_val.get("id"), Some(&json!(1)));

    let shut = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "shutdown",
        "params": null,
    })
    .to_string();
    write_framed_raw(writer, &shut).expect("write shutdown");
    let raw_shut = read_framed_message(reader)
        .expect("read shutdown")
        .expect("shutdown frame");
    let shut_val: Value = serde_json::from_str(&raw_shut).expect("parse shutdown");
    assert_eq!(shut_val.get("id"), Some(&json!(2)));

    let exit = json!({
        "jsonrpc": "2.0",
        "method": "exit",
        "params": null,
    })
    .to_string();
    write_framed_raw(writer, &exit).expect("write exit");
}

// ---------------------------------------------------------------------------
// document.rs
// ---------------------------------------------------------------------------

#[test]
fn test_document_store_open_close_and_paths() {
    let mut store = DocumentStore::new();
    let uri = Uri::from_str("file:///workspace/./demo//Main.java").expect("uri");
    assert!(!store.is_open(&uri));
    assert!(store.get(&uri).is_none());
    assert!(store.close(&uri).is_none());
    assert_eq!(
        store.path_for_uri(&uri),
        PathBuf::from("/workspace/demo/Main.java")
    );

    // Unregistered path falls back to `path_to_uri`.
    let fallback_uri = store
        .uri_for_path(Path::new("/unregistered/Foo.java"))
        .expect("fallback uri");
    assert_eq!(fallback_uri.as_str(), "file:///unregistered/Foo.java");

    // Registering a non-open path maps it cleanly and keeps the first registration.
    let reg_uri = Uri::from_str("file:///registered/Bar.java").expect("reg uri");
    let reg_uri_alt = Uri::from_str("file:///registered/Alt.java").expect("alt uri");
    store.register_path(Path::new("/registered/./Bar.java"), reg_uri.clone());
    store.register_path(Path::new("/registered/Bar.java"), reg_uri_alt);
    assert_eq!(
        store.uri_for_path(Path::new("/registered/Bar.java")),
        Some(reg_uri)
    );

    let opened_path = store.open(uri.clone(), 1, "class Main {}\n".to_string());
    assert_eq!(opened_path, PathBuf::from("/workspace/demo/Main.java"));
    assert!(store.is_open(&uri));
    assert_eq!(store.get(&uri).map(|d| d.version), Some(1));
    assert_eq!(store.open_documents().count(), 1);
    assert_eq!(store.path_for_uri(&uri), opened_path);

    assert_eq!(store.close(&uri), Some(opened_path));
    assert!(!store.is_open(&uri));
    assert_eq!(store.open_documents().count(), 0);

    // Relative and Windows path normalization (no leading slash).
    assert_eq!(
        normalize_path(Path::new("src\\./demo//Main.java")),
        PathBuf::from("src/demo/Main.java")
    );
    assert_eq!(
        normalize_path(Path::new("C:\\work\\Main.java")),
        PathBuf::from("C:/work/Main.java")
    );
}

#[test]
fn test_document_store_incremental_and_full_edits() {
    let mut store = DocumentStore::new();
    let uri = Uri::from_str("file:///workspace/Edit.java").expect("uri");

    // Unopened document ignores apply_changes.
    assert!(
        store
            .apply_changes(&uri, 1, &[], PositionEncoding::Utf16)
            .is_none()
    );

    store.open(
        uri.clone(),
        1,
        "class Main {\r\n    String s = \"☕🚀\";\r\n}\r\n".to_string(),
    );

    // Incremental edits with UTF-16 (`☕` = 1 unit, `🚀` = 2 units) plus out-of-range clamping.
    let (_, updated) = store
        .apply_changes(
            &uri,
            2,
            &[
                TextDocumentContentChangeEvent {
                    range: Some(Range::new(Position::new(1, 16), Position::new(1, 19))),
                    range_length: None,
                    text: "ok".to_string(),
                },
                TextDocumentContentChangeEvent {
                    range: Some(Range::new(Position::new(99, 50), Position::new(0, 0))),
                    range_length: None,
                    text: "// end\n".to_string(),
                },
            ],
            PositionEncoding::Utf16,
        )
        .expect("incremental edit");
    assert!(updated.contains("String s = \"ok\";"), "updated={updated}");
    assert!(updated.ends_with("// end\n"), "updated={updated}");
    assert_eq!(store.get(&uri).map(|d| d.version), Some(2));

    // Full-document replacement (range: None).
    let (_, replaced) = store
        .apply_changes(
            &uri,
            3,
            &[TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "class Replaced {}\n".to_string(),
            }],
            PositionEncoding::Utf8,
        )
        .expect("full replace");
    assert_eq!(replaced, "class Replaced {}\n");
    assert_eq!(store.get(&uri).map(|d| d.version), Some(3));
}

// ---------------------------------------------------------------------------
// position.rs
// ---------------------------------------------------------------------------

#[test]
fn test_position_encoding_negotiation() {
    assert_eq!(PositionEncoding::Utf8.as_lsp_str(), "utf-8");
    assert_eq!(PositionEncoding::Utf16.as_lsp_str(), "utf-16");
    assert_eq!(PositionEncoding::Utf32.as_lsp_str(), "utf-32");

    assert_eq!(PositionEncoding::negotiate(None), PositionEncoding::Utf16);
    assert_eq!(
        PositionEncoding::negotiate(Some(&[PositionEncodingKind::new("utf-16")])),
        PositionEncoding::Utf16
    );
    assert_eq!(
        PositionEncoding::negotiate(Some(&[PositionEncodingKind::new("utf-8")])),
        PositionEncoding::Utf8
    );
    assert_eq!(
        PositionEncoding::negotiate(Some(&[PositionEncodingKind::new("utf-32")])),
        PositionEncoding::Utf32
    );
    assert_eq!(
        PositionEncoding::negotiate(Some(&[
            PositionEncodingKind::new("unknown-enc"),
            PositionEncodingKind::new("utf-32"),
        ])),
        PositionEncoding::Utf32
    );
    assert_eq!(
        PositionEncoding::negotiate(Some(&[PositionEncodingKind::new("latin1")])),
        PositionEncoding::Utf16
    );
    assert_eq!(
        PositionEncoding::negotiate(Some(&[])),
        PositionEncoding::Utf16
    );
}

#[test]
fn test_position_offset_clamping_and_ranges() {
    // CRLF with 4-byte emoji `🚀` (bytes 1..5) on line 0 and 3-byte `☕` on line 1.
    let text = "a🚀b\r\nc☕d\r\n";
    let sf = SourceFile::new(FileId(0), "/test/Pos.java", text);

    // Mid-character byte offset 3 backs up to char boundary at byte 1 (`'a'`).
    assert_eq!(
        offset_to_position(&sf, 3, PositionEncoding::Utf8),
        Position::new(0, 1)
    );
    assert_eq!(
        offset_to_position(&sf, 3, PositionEncoding::Utf16),
        Position::new(0, 1)
    );
    assert_eq!(
        offset_to_position(&sf, 3, PositionEncoding::Utf32),
        Position::new(0, 1)
    );

    // Mid-character UTF-8 column clamps back to valid char boundary.
    assert_eq!(
        position_to_offset(&sf, Position::new(0, 3), PositionEncoding::Utf8),
        1
    );

    // Past-EOF line clamps to text.len().
    let text_len = u32::try_from(text.len()).expect("len u32");
    assert_eq!(
        position_to_offset(&sf, Position::new(99, 0), PositionEncoding::Utf16),
        text_len
    );
    // Past-EOL character clamps to end of line.
    let eol_utf8 = position_to_offset(&sf, Position::new(0, 500), PositionEncoding::Utf8);
    let eol_utf16 = position_to_offset(&sf, Position::new(0, 500), PositionEncoding::Utf16);
    let eol_utf32 = position_to_offset(&sf, Position::new(0, 500), PositionEncoding::Utf32);
    assert_eq!(eol_utf8, eol_utf16);
    assert_eq!(eol_utf16, eol_utf32);

    // Line 1 roundtrip & Range conversions (including inverted range clamping).
    let d_off = u32::try_from(text.find('d').expect("d")).expect("d u32");
    let pos_d = offset_to_position(&sf, d_off, PositionEncoding::Utf16);
    assert_eq!(pos_d, Position::new(1, 2));
    assert_eq!(
        position_to_offset(&sf, pos_d, PositionEncoding::Utf16),
        d_off
    );

    let lsp_range = text_range_to_lsp(&sf, TextRange::new(1, d_off), PositionEncoding::Utf16);
    assert_eq!(
        lsp_range_to_text(&sf, lsp_range, PositionEncoding::Utf16),
        TextRange::new(1, d_off)
    );
    let inverted = lsp_range_to_text(
        &sf,
        Range::new(Position::new(1, 2), Position::new(0, 1)),
        PositionEncoding::Utf16,
    );
    assert_eq!(inverted, TextRange::new(d_off, d_off));
}

#[test]
fn test_position_uri_conversions() {
    // Windows drive URI normalization.
    let win_uri = Uri::from_str("file:///C:/foo/Bar.java").expect("win uri");
    assert_eq!(uri_to_path(&win_uri), PathBuf::from("C:/foo/Bar.java"));

    // file://localhost with query and fragment.
    let localhost_uri = Uri::from_str("file://localhost/tmp/Test.java?v=1#top").expect("lh uri");
    assert_eq!(uri_to_path(&localhost_uri), PathBuf::from("/tmp/Test.java"));

    // Lowercase and uppercase percent-encoded hex, plus non-UTF-8 byte lossy decode.
    let lower_hex = Uri::from_str("file:///tmp/caf%c3%a9.java").expect("lower hex");
    assert_eq!(uri_to_path(&lower_hex), PathBuf::from("/tmp/café.java"));
    let upper_hex = Uri::from_str("file:///tmp/star%2A%C3%A9.java").expect("upper hex");
    assert_eq!(uri_to_path(&upper_hex), PathBuf::from("/tmp/star*é.java"));
    let invalid_utf8 = Uri::from_str("file:///tmp/bad%FF.java").expect("invalid utf8 uri");
    assert!(uri_to_path(&invalid_utf8).to_string_lossy().contains("bad"));

    // Non-file scheme URI.
    let untitled = Uri::from_str("untitled:Untitled-1").expect("untitled");
    assert_eq!(uri_to_path(&untitled), PathBuf::from("untitled:Untitled-1"));

    // path_to_uri on relative path, Windows path, and Unicode path.
    let rel_uri = path_to_uri(Path::new("rel/my file/Main.java")).expect("rel uri");
    assert_eq!(rel_uri.as_str(), "file:///rel/my%20file/Main.java");
    let win_path_uri = path_to_uri(Path::new("C:\\Users\\my app\\Main.java")).expect("win path");
    assert_eq!(win_path_uri.as_str(), "file:///C:/Users/my%20app/Main.java");
    let uni_uri = path_to_uri(Path::new("/tmp/café/Main.java")).expect("uni uri");
    assert_eq!(uri_to_path(&uni_uri), PathBuf::from("/tmp/café/Main.java"));
}

// ---------------------------------------------------------------------------
// jsonrpc.rs & transport.rs
// ---------------------------------------------------------------------------

#[test]
fn test_jsonrpc_types_and_framing() {
    let ok_resp = RpcResponse::ok(RequestId::Number(7), json!({"ok": true}));
    assert_eq!(ok_resp.jsonrpc, "2.0");
    assert!(ok_resp.error.is_none());

    let err_num = RpcResponse::err(
        Some(RequestId::Number(8)),
        error_codes::INVALID_REQUEST,
        "bad req",
    );
    assert_eq!(err_num.error.as_ref().map(|e| e.code), Some(-32600));

    let err_str = RpcResponse::err(
        Some(RequestId::String("req-1".to_string())),
        error_codes::METHOD_NOT_FOUND,
        "missing",
    );
    assert_eq!(err_str.id, Some(RequestId::String("req-1".to_string())));

    let err_none = RpcResponse::err(None, error_codes::PARSE_ERROR, "parse");
    assert!(err_none.id.is_none());

    // Deserializing messages without `"jsonrpc"` triggers `default_jsonrpc()`.
    let inc: IncomingMessage =
        serde_json::from_str(r#"{"id":1,"method":"shutdown"}"#).expect("inc");
    assert_eq!(inc.jsonrpc, "2.0");
    let resp_def: RpcResponse = serde_json::from_str(r#"{"id":1,"result":null}"#).expect("resp");
    assert_eq!(resp_def.jsonrpc, "2.0");
    let notif_def: RpcNotification =
        serde_json::from_str(r#"{"method":"exit","params":null}"#).expect("notif");
    assert_eq!(notif_def.jsonrpc, "2.0");

    // Roundtrip both Response and Notification through write_framed_message with small BufReader.
    let mut framed = Vec::new();
    write_framed_message(&mut framed, &OutgoingMessage::Response(ok_resp)).expect("write resp");
    write_framed_message(
        &mut framed,
        &OutgoingMessage::Notification(RpcNotification::new("test/n", json!(1))),
    )
    .expect("write notif");
    let mut small_reader = BufReader::with_capacity(4, Cursor::new(framed));
    assert!(
        read_framed_message(&mut small_reader)
            .expect("r1")
            .is_some()
    );
    assert!(
        read_framed_message(&mut small_reader)
            .expect("r2")
            .is_some()
    );
    assert!(
        read_framed_message(&mut small_reader)
            .expect("eof")
            .is_none()
    );

    // Multi-header frame with lowercase `content-length` and a colon-less header line.
    let multi = b"Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nNoColonHeader\r\ncontent-length: 2\r\n\r\n{}";
    let mut cur = Cursor::new(multi.as_slice());
    assert_eq!(
        read_framed_message(&mut cur).expect("multi"),
        Some("{}".to_string())
    );
}

#[test]
fn test_jsonrpc_framing_error_cases() {
    let mut empty = Cursor::new(Vec::<u8>::new());
    assert_eq!(read_framed_message(&mut empty).expect("empty"), None);

    let mut eof_headers = Cursor::new(b"Content-Length: 2\r\n".as_slice());
    assert!(read_framed_message(&mut eof_headers).is_err());

    let too_many = "X-H: 1\r\n".repeat(65);
    let mut many_cur = Cursor::new(too_many.into_bytes());
    assert!(read_framed_message(&mut many_cur).is_err());

    let mut bad_len = Cursor::new(b"Content-Length: nope\r\n\r\n".as_slice());
    assert!(read_framed_message(&mut bad_len).is_err());

    let mut huge_len = Cursor::new(b"Content-Length: 999999999\r\n\r\n".as_slice());
    assert!(read_framed_message(&mut huge_len).is_err());

    let mut no_len = Cursor::new(b"Content-Type: application/json\r\n\r\n{}".as_slice());
    assert!(read_framed_message(&mut no_len).is_err());

    let mut trunc = Cursor::new(b"Content-Length: 10\r\n\r\n{}".as_slice());
    assert!(read_framed_message(&mut trunc).is_err());

    let mut bad_body = Cursor::new(b"Content-Length: 2\r\n\r\n\xff\xfe".as_slice());
    assert!(read_framed_message(&mut bad_body).is_err());

    let mut mid_line = Cursor::new(b"Content-Length: 2".as_slice());
    assert!(read_framed_message(&mut mid_line).is_err());

    let long_header = format!("X-Long: {}\r\n\r\n", "a".repeat(8200));
    let mut long_cur = Cursor::new(long_header.into_bytes());
    assert!(read_framed_message(&mut long_cur).is_err());

    let mut bad_hdr = Cursor::new(b"X-Bad: \xff\xfe\r\n\r\n".as_slice());
    assert!(read_framed_message(&mut bad_hdr).is_err());
}

#[test]
fn test_transport_serve_streams_and_tcp() {
    // Clean initialize -> shutdown -> exit returns exit code 0.
    let mut input = Vec::new();
    for msg in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}),
        json!({"jsonrpc":"2.0","id":2,"method":"shutdown","params":null}),
        json!({"jsonrpc":"2.0","method":"exit","params":null}),
    ] {
        write_framed_raw(&mut input, &msg.to_string()).expect("frame");
    }
    let mut server = make_fast_server();
    let mut out = Vec::new();
    let code = transport::serve_streams(&mut Cursor::new(input), &mut out, &mut server)
        .expect("serve clean");
    assert_eq!(code, 0);
    assert!(server.has_exited());
    assert!(!out.is_empty());

    // EOF without shutdown returns exit code 1 (reaches end of loop).
    let mut server_eof = make_fast_server();
    let mut out_eof = Vec::new();
    let code_eof = transport::serve_streams(
        &mut Cursor::new(Vec::<u8>::new()),
        &mut out_eof,
        &mut server_eof,
    )
    .expect("serve eof");
    assert_eq!(code_eof, 1);

    // Shutdown followed by EOF (no exit notification) returns 0.
    let mut shut_only = Vec::new();
    write_framed_raw(
        &mut shut_only,
        &json!({"jsonrpc":"2.0","id":1,"method":"shutdown","params":null}).to_string(),
    )
    .expect("frame shut");
    let mut server_shut = make_fast_server();
    let mut out_shut = Vec::new();
    let code_shut =
        transport::serve_streams(&mut Cursor::new(shut_only), &mut out_shut, &mut server_shut)
            .expect("serve shut eof");
    assert_eq!(code_shut, 0);

    // Malformed frame returns error.
    let mut server_err = make_fast_server();
    let mut out_err = Vec::new();
    assert!(
        transport::serve_streams(
            &mut Cursor::new(b"Content-Length: bad\r\n\r\n".as_slice()),
            &mut out_err,
            &mut server_err,
        )
        .is_err()
    );

    // serve_tcp bind failure and live loopback roundtrip.
    let mut bad_tcp_server = make_fast_server();
    assert!(transport::serve_tcp("127.0.0.1:99999", &mut bad_tcp_server).is_err());

    let addr = pick_ephemeral_addr();
    let addr_str = addr.to_string();
    let handle = thread::spawn(move || {
        let mut tcp_server = make_fast_server();
        transport::serve_tcp(&addr_str, &mut tcp_server)
    });
    let stream = connect_with_retry(addr);
    let read_stream = stream.try_clone().expect("clone tcp");
    let mut reader = BufReader::new(read_stream);
    let mut writer = BufWriter::new(stream);
    run_framed_handshake(&mut reader, &mut writer);
    drop(writer);
    drop(reader);
    let tcp_code = handle.join().expect("join tcp thread").expect("serve_tcp");
    assert_eq!(tcp_code, 0);
}

// ---------------------------------------------------------------------------
// formatter.rs
// ---------------------------------------------------------------------------

#[test]
fn test_formatter_blank_tabs_range_and_options() {
    let opts = default_fmt_opts();

    assert_eq!(
        format_source("   \n\t\n", SourceVersion::Java25, &opts),
        "\n"
    );
    let no_final_nl = FormattingOptions {
        insert_final_newline: Some(false),
        trim_final_newlines: Some(false),
        ..default_fmt_opts()
    };
    assert_eq!(
        format_source("   \t  ", SourceVersion::Java25, &no_final_nl),
        ""
    );
    assert_eq!(
        format_source("class A {}", SourceVersion::Java25, &no_final_nl),
        "class A {}"
    );

    let clean = "public class Clean {\n    int x = 1;\n}\n";
    assert!(
        format_document(clean, SourceVersion::Java25, &opts, PositionEncoding::Utf16).is_empty()
    );
    assert!(
        format_range(
            clean,
            Range::new(Position::new(0, 0), Position::new(2, 1)),
            SourceVersion::Java25,
            &opts,
            PositionEncoding::Utf16,
        )
        .is_empty()
    );

    // format_range with matching line count edits only dirty lines inside selection (CRLF too).
    let messy_same_lines =
        "public class Demo {\r\n    int ok = 1;\r\n    int bad=1+2;\r\n    int out=3+4;\r\n}\r\n";
    let range_edits = format_range(
        messy_same_lines,
        Range::new(Position::new(1, 0), Position::new(2, 16)),
        SourceVersion::Java25,
        &opts,
        PositionEncoding::Utf16,
    );
    assert_eq!(range_edits.len(), 1);
    assert_eq!(
        range_edits.first().map(|e| e.new_text.as_str()),
        Some("    int bad = 1 + 2;")
    );

    // format_range falls back to format_document when blank-line collapsing changes line count.
    let messy_extra_blanks = "public class Demo {\n\n\n    int x=1;\n}\n";
    let fallback_edits = format_range(
        messy_extra_blanks,
        Range::new(Position::new(0, 0), Position::new(4, 1)),
        SourceVersion::Java25,
        &opts,
        PositionEncoding::Utf16,
    );
    assert_eq!(fallback_edits.len(), 1);

    // Tab indentation (`insert_spaces: false`) and trailing blank handling.
    let tab_opts = FormattingOptions {
        tab_size: 4,
        insert_spaces: false,
        ..default_fmt_opts()
    };
    let tabbed = format_source("class T{\nint x=1;\n}\n", SourceVersion::Java25, &tab_opts);
    assert!(tabbed.contains("\tint x = 1;"), "tabbed={tabbed}");
    assert_eq!(
        format_source("class A {}\n\n\n", SourceVersion::Java25, &opts),
        "class A {}\n"
    );
    assert_eq!(
        format_source("class A {}\n\n", SourceVersion::Java25, &no_final_nl),
        "class A {}\n"
    );
}

#[test]
fn test_formatter_comments_blocks_and_continuations() {
    let opts = default_fmt_opts();
    let formatted = format_source(SHOWCASE_JAVA, SourceVersion::Java25, &opts);
    assert!(
        formatted.contains(" * Javadoc summary"),
        "out:\n{formatted}"
    );
    assert!(
        formatted.contains(" * unstarred continuation"),
        "out:\n{formatted}"
    );
    assert!(formatted.contains("void empty() {}"), "out:\n{formatted}");
    assert!(
        formatted.contains("public <T> T demo("),
        "out:\n{formatted}"
    );
    assert!(
        formatted.contains("List<List<String>> nested"),
        "out:\n{formatted}"
    );
    assert!(formatted.contains("List<?> wild"), "out:\n{formatted}");
    assert!(
        formatted.contains("Map<?, String> pair"),
        "out:\n{formatted}"
    );
    assert!(formatted.contains("line1\n\n"), "out:\n{formatted}");
}

#[test]
fn test_formatter_switches_operators_and_malformed_syntax() {
    let opts = default_fmt_opts();
    let formatted = format_source(OPS_JAVA, SourceVersion::Java25, &opts);
    assert!(formatted.contains("int bits = ~1;"), "out:\n{formatted}");
    assert!(
        formatted.contains("boolean neg = !flag;"),
        "out:\n{formatted}"
    );
    assert!(formatted.contains("int p = i++ + 1;"), "out:\n{formatted}");
    assert!(
        formatted.contains("int q = i-- == 0 ? a : b;"),
        "out:\n{formatted}"
    );
    assert!(
        formatted.contains("int u = -1 + (+2);"),
        "out:\n{formatted}"
    );
    assert!(formatted.contains("case 1:"), "out:\n{formatted}");
    assert!(formatted.contains("default:"), "out:\n{formatted}");
    assert!(
        formatted.contains("case String s when (s.length() > 0) -> s;"),
        "out:\n{formatted}"
    );
    assert!(formatted.contains("return -x;"), "out:\n{formatted}");

    // Malformed / unclosed syntax (including unclosed text block with trailing spaces).
    let malformed = "class Broken {\n    String s = \"\"\"\n        trailing   ";
    let safe = format_source(malformed, SourceVersion::Java25, &opts);
    assert!(!safe.is_empty());
    assert!(!safe.trim_end_matches('\n').ends_with(' '));
}

// ---------------------------------------------------------------------------
// project.rs
// ---------------------------------------------------------------------------

#[test]
fn test_project_discovery_non_maven_and_invalid_pom() {
    let dir = tempfile::tempdir().expect("tempdir");

    // Nonexistent root hits both `!root.exists()` and `!scan_root.is_dir()`.
    let missing = dir.path().join("does-not-exist");
    let empty_proj = project::discover_workspace(&[missing], &LspConfig::default());
    assert!(empty_proj.source_path.is_empty());
    assert!(empty_proj.source_files.is_empty());

    // Non-Maven Gradle-style workspace with ignored dirs and non-Java files.
    let gradle_dir = dir.path().join("gradle_ws");
    fs::create_dir_all(gradle_dir.join("src/main/java/app")).expect("mkdir main");
    fs::create_dir_all(gradle_dir.join("src/main/java/.git")).expect("mkdir inner git");
    fs::create_dir_all(gradle_dir.join("src/test/java/app")).expect("mkdir test");
    fs::create_dir_all(gradle_dir.join("build/classes")).expect("mkdir build");
    fs::create_dir_all(gradle_dir.join("node_modules")).expect("mkdir nm");
    fs::create_dir_all(gradle_dir.join("target")).expect("mkdir target");
    fs::write(gradle_dir.join("build.gradle.kts"), "plugins { java }\n").expect("write kts");
    fs::write(
        gradle_dir.join("src/main/java/app/App.java"),
        "package app; public class App {}\n",
    )
    .expect("write App");
    fs::write(gradle_dir.join("src/main/java/app/README.md"), "# docs\n").expect("write readme");
    fs::write(
        gradle_dir.join("src/test/java/app/AppTest.java"),
        "package app; class AppTest {}\n",
    )
    .expect("write AppTest");
    fs::write(
        gradle_dir.join("src/main/java/.git/Ignored.java"),
        "class Ignored {}\n",
    )
    .expect("write ignored git");

    let gradle_proj = project::discover_workspace(&[gradle_dir], &LspConfig::default());
    assert!(gradle_proj.source_path.len() >= 2);
    assert!(
        gradle_proj
            .source_files
            .iter()
            .any(|(p, _)| p.ends_with("App.java"))
    );
    assert!(
        !gradle_proj
            .source_files
            .iter()
            .any(|(p, _)| p.ends_with("Ignored.java"))
    );

    // Plain directory without src/main/java or src falls back to root itself.
    let plain_dir = dir.path().join("plain_ws");
    fs::create_dir_all(&plain_dir).expect("mkdir plain");
    fs::write(plain_dir.join("Main.java"), "class Main {}\n").expect("write Main");
    let plain_proj =
        project::discover_workspace(slice::from_ref(&plain_dir), &LspConfig::default());
    assert_eq!(plain_proj.source_path, vec![plain_dir]);
    assert_eq!(plain_proj.source_files.len(), 1);

    // Invalid XML pom.xml logs a warning and returns cleanly.
    let bad_pom_dir = dir.path().join("bad_pom");
    fs::create_dir_all(&bad_pom_dir).expect("mkdir bad pom");
    fs::write(bad_pom_dir.join("pom.xml"), "<project><broken").expect("write bad pom");
    let bad_proj = project::discover_workspace(&[bad_pom_dir], &LspConfig::default());
    assert!(bad_proj.java_version.is_none());
}

#[test]
fn test_project_discovery_maven_multi_module_and_properties() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    fs::create_dir_all(root.join("custom-src")).expect("custom-src");
    fs::create_dir_all(root.join("custom-test")).expect("custom-test");
    fs::create_dir_all(root.join("target/classes")).expect("target/classes");
    fs::create_dir_all(root.join("target/test-classes")).expect("target/test-classes");
    fs::create_dir_all(root.join("sub/src/main/java")).expect("sub src");
    fs::write(root.join("custom-src/Root.java"), "class Root {}\n").expect("Root.java");
    fs::write(root.join("sub/src/main/java/Sub.java"), "class Sub {}\n").expect("Sub.java");
    fs::write(root.join("pom.xml"), MULTI_MODULE_PARENT_POM).expect("write parent pom");
    fs::write(root.join("sub/pom.xml"), MULTI_MODULE_CHILD_POM).expect("write child pom");

    let discovered = project::discover_workspace(&[root.to_path_buf()], &LspConfig::default());
    assert_eq!(discovered.java_version, Some(SourceVersion::Java17));
    assert!(
        discovered
            .class_path
            .iter()
            .any(|p| p.ends_with("target/classes"))
    );
    assert!(
        discovered
            .source_path
            .iter()
            .any(|p| p.ends_with("custom-src"))
    );
    assert!(
        discovered
            .source_files
            .iter()
            .any(|(p, _)| p.ends_with("Sub.java"))
    );
}

#[test]
fn test_project_java_version_fallbacks_and_m2_paths() {
    let dir = tempfile::tempdir().expect("tempdir");

    // POM with no java version properties -> None.
    let no_ver = dir.path().join("no_ver");
    fs::create_dir_all(&no_ver).expect("mkdir");
    fs::write(
        no_ver.join("pom.xml"),
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>g</groupId><artifactId>a</artifactId><version>1</version>
</project>"#,
    )
    .expect("write");
    assert_eq!(
        project::discover_workspace(&[no_ver], &LspConfig::default()).java_version,
        None
    );

    // POM with `<java.version>11</java.version>`.
    let jver = dir.path().join("jver");
    fs::create_dir_all(&jver).expect("mkdir");
    fs::write(
        jver.join("pom.xml"),
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>g</groupId><artifactId>a</artifactId><version>1</version>
  <properties><java.version>11</java.version></properties>
</project>"#,
    )
    .expect("write");
    assert_eq!(
        project::discover_workspace(&[jver], &LspConfig::default()).java_version,
        Some(SourceVersion::Java11)
    );

    // m2_jar_path classifier and invalid coordinate checks.
    let repo = dir.path();
    let with_cls = project::m2_jar_path(repo, "com.example", "demo", "1.0", Some("sources"))
        .expect("classifier jar");
    assert!(with_cls.ends_with("demo-1.0-sources.jar"));
    let empty_cls =
        project::m2_jar_path(repo, "com.example", "demo", "1.0", Some("")).expect("empty cls");
    assert!(empty_cls.ends_with("demo-1.0.jar"));
    assert!(project::m2_jar_path(repo, "com.example", "demo", "1.0", Some("../evil")).is_none());
    assert!(project::m2_jar_path(repo, "", "demo", "1.0", None).is_none());
    assert!(project::m2_jar_path(repo, "com.example", "a\\b", "1.0", None).is_none());
    assert!(project::m2_jar_path(repo, "com.example", "a\0b", "1.0", None).is_none());
}

#[test]
fn test_project_resolve_dependencies_offline_invalid_coord() {
    // Version `"1:2"` passes `m2_jar_path` but is rejected locally by `ArtifactCoordinate::new`
    // before any network traffic is attempted.
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("pom.xml"),
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>org.example</groupId>
  <artifactId>app</artifactId>
  <version>1.0.0</version>
  <dependencies>
    <dependency>
      <groupId>org.example</groupId>
      <artifactId>invalid-coord</artifactId>
      <version>1:2</version>
    </dependency>
  </dependencies>
</project>
"#,
    )
    .expect("write pom");

    let cfg = LspConfig {
        resolve_dependencies: true,
        ..LspConfig::default()
    };

    // Outside Tokio runtime: executes `resolve_missing_online_inner` directly.
    let sync_discovered = project::discover_workspace(&[dir.path().to_path_buf()], &cfg);
    assert!(sync_discovered.class_path.is_empty());

    // Inside Tokio runtime: isolates `block_on` onto a helper thread.
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("tokio rt");
    let _guard = rt.enter();
    let async_discovered = project::discover_workspace(&[dir.path().to_path_buf()], &cfg);
    assert!(async_discovered.class_path.is_empty());
}

// ---------------------------------------------------------------------------
// server.rs
// ---------------------------------------------------------------------------

#[test]
fn test_server_lifecycle_errors_and_debug() {
    assert_eq!(source_version_from_major(21), Some(SourceVersion::Java21));
    assert_eq!(source_version_from_major(999), None);

    let mut server = make_fast_server();
    let dbg = format!("{server:?}");
    assert!(dbg.contains("LspServer"), "dbg={dbg}");
    assert_eq!(
        server.workspace().options().source_version,
        SourceVersion::Java25
    );
    assert_eq!(server.position_encoding(), PositionEncoding::Utf16);

    // Invalid JSON -> PARSE_ERROR; client response (no method) -> empty.
    let parse_msgs = server.handle_raw("{not valid json");
    assert!(matches!(
        parse_msgs.first(),
        Some(OutgoingMessage::Response(r))
            if r.error.as_ref().map(|e| e.code) == Some(error_codes::PARSE_ERROR)
    ));
    assert!(
        server
            .handle_raw(r#"{"jsonrpc":"2.0","id":1,"result":null}"#)
            .is_empty()
    );

    // Request before initialize -> SERVER_NOT_INITIALIZED.
    let pre_init = send_request(&mut server, 2, "textDocument/hover", &json!({}));
    assert_eq!(
        pre_init.error.as_ref().map(|e| e.code),
        Some(error_codes::SERVER_NOT_INITIALIZED)
    );

    // Initialize with UTF-8 encoding and workspaceFolders.
    let init = send_request(
        &mut server,
        3,
        "initialize",
        &json!({
            "capabilities": { "general": { "positionEncodings": ["utf-8"] } },
            "workspaceFolders": [{ "uri": "file:///workspace", "name": "ws" }],
        }),
    );
    assert!(init.error.is_none());
    assert_eq!(server.position_encoding(), PositionEncoding::Utf8);
    let _ = send_notification(&mut server, "initialized", &json!({}));

    // Invalid params -> INVALID_PARAMS.
    let bad_params = send_request(&mut server, 4, "textDocument/hover", &json!({"bad": 1}));
    assert_eq!(
        bad_params.error.as_ref().map(|e| e.code),
        Some(error_codes::INVALID_PARAMS)
    );

    // Unsupported LSP methods -> METHOD_NOT_FOUND; unknown notifications -> empty.
    for (idx, method) in [
        "textDocument/onTypeFormatting",
        "textDocument/selectionRange",
        "textDocument/linkedEditingRange",
        "completionItem/resolve",
        "codeLens/resolve",
        "custom/unknown",
    ]
    .iter()
    .enumerate()
    {
        let req_id = i64::try_from(idx + 10).expect("id");
        let resp = send_request(&mut server, req_id, method, &json!({}));
        assert_eq!(
            resp.error.as_ref().map(|e| e.code),
            Some(error_codes::METHOD_NOT_FOUND)
        );
    }
    for method in [
        "$/cancelRequest",
        "$/setTrace",
        "workspace/didChangeWorkspaceFolders",
    ] {
        assert!(send_notification(&mut server, method, &json!({})).is_empty());
    }

    // Shutdown + post-shutdown request -> INVALID_REQUEST + exit.
    assert!(
        send_request(&mut server, 90, "shutdown", &Value::Null)
            .error
            .is_none()
    );
    let post_shut = send_request(&mut server, 91, "textDocument/hover", &json!({}));
    assert_eq!(
        post_shut.error.as_ref().map(|e| e.code),
        Some(error_codes::INVALID_REQUEST)
    );
    let _ = send_notification(&mut server, "exit", &Value::Null);
    assert!(server.has_exited());
    assert_eq!(server.exit_code(), 0);
}

#[test]
fn test_server_initialize_variants_and_project_discovery() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cp_dir = tmp.path().join("cp");
    let src_dir = tmp.path().join("src");
    fs::create_dir_all(&cp_dir).expect("cp");
    fs::create_dir_all(&src_dir).expect("src");

    // 1. Typed initialize with rootUri, UTF-32 encoding, and full initializationOptions.
    let mut s1 = make_fast_server();
    let r1 = send_request(
        &mut s1,
        1,
        "initialize",
        &json!({
            "rootUri": "file:///workspace",
            "capabilities": { "general": { "positionEncodings": ["utf-32"] } },
            "initializationOptions": {
                "javaVersion": 21,
                "classPath": [cp_dir],
                "sourcePath": [src_dir],
                "resolveDependencies": true,
                "inMemoryOnly": true,
            },
        }),
    );
    assert!(r1.error.is_none());
    assert_eq!(s1.position_encoding(), PositionEncoding::Utf32);

    // 2. Lenient initialize fallback with workspaceFolders & project discovery.
    let cp_index = Arc::new(ClassPathIndex::from_options(&fast_options()).expect("cp index"));
    let mut s2 = LspServer::with_classpath(fast_options(), cp_index, LspConfig::default())
        .with_project_discovery(Box::new(move |_roots, _cfg| DiscoveredProject {
            java_version: Some(SourceVersion::Java21),
            class_path: vec![cp_dir.clone(), cp_dir.clone()],
            source_path: vec![src_dir.clone(), src_dir.clone()],
            source_files: vec![(
                PathBuf::from("/ws/Discovered.java"),
                "public class Discovered{\nint x=1;\n}\n".to_string(),
            )],
        }));
    let r2 = send_request(
        &mut s2,
        1,
        "initialize",
        &json!({
            "processId": "not-a-number",
            "capabilities": { "general": { "positionEncodings": ["utf-8"] } },
            "workspaceFolders": [{ "uri": "file:///ws", "name": "ws" }],
        }),
    );
    assert!(r2.error.is_none());
    assert_eq!(s2.position_encoding(), PositionEncoding::Utf8);

    // Format a preloaded (non-open) workspace document to exercise `document_text` fallback.
    let fmt = send_request(
        &mut s2,
        2,
        "textDocument/formatting",
        &json!({
            "textDocument": { "uri": "file:///ws/Discovered.java" },
            "options": { "tabSize": 4, "insertSpaces": true },
        }),
    );
    assert!(
        fmt.result
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
    );

    // 3. Lenient initialize fallback with rootUri (no workspaceFolders).
    let mut s3 = make_fast_server();
    let r3 = send_request(
        &mut s3,
        1,
        "initialize",
        &json!({
            "processId": "invalid",
            "rootUri": "file:///ws-root",
            "capabilities": {},
        }),
    );
    assert!(r3.error.is_none());
}

#[test]
fn test_server_document_sync_notifications() {
    let vfs = Arc::new(MemoryFileSystem::new());
    vfs.set_text("/ws/Disk.java", "public class Disk { int a = 1; }\n");

    let mut server =
        LspServer::new(fast_options(), vfs, LspConfig::default()).expect("server with memory vfs");
    init_server(&mut server);

    assert!(send_notification(&mut server, "textDocument/didOpen", &json!({})).is_empty());

    let disk_uri = "file:///ws/Disk.java";
    let temp_uri = "file:///ws/Temp.java";
    let _ = open_doc(
        &mut server,
        disk_uri,
        1,
        "public class Disk { int a = 1; }\n",
    );
    let _ = open_doc(
        &mut server,
        temp_uri,
        1,
        "public class Temp { int t = 1; }\n",
    );

    // Incremental didChange, full didChange, unopened didChange, invalid didChange.
    let ch1 = send_notification(
        &mut server,
        "textDocument/didChange",
        &json!({
            "textDocument": { "uri": disk_uri, "version": 2 },
            "contentChanges": [{
                "range": { "start": { "line": 0, "character": 28 }, "end": { "line": 0, "character": 29 } },
                "text": "2",
            }],
        }),
    );
    assert!(!ch1.is_empty());
    let ch2 = send_notification(
        &mut server,
        "textDocument/didChange",
        &json!({
            "textDocument": { "uri": temp_uri, "version": 2 },
            "contentChanges": [{ "text": "public class Temp { int t = 2; }\n" }],
        }),
    );
    assert!(!ch2.is_empty());
    assert!(
        send_notification(
            &mut server,
            "textDocument/didChange",
            &json!({
                "textDocument": { "uri": "file:///ws/Missing.java", "version": 1 },
                "contentChanges": [],
            }),
        )
        .is_empty()
    );
    assert!(send_notification(&mut server, "textDocument/didChange", &json!({})).is_empty());

    // didSave with text and without text.
    assert!(
        !send_notification(
            &mut server,
            "textDocument/didSave",
            &json!({
                "textDocument": { "uri": temp_uri },
                "text": "public class Temp { int t = 3; }\n",
            }),
        )
        .is_empty()
    );
    assert!(
        !send_notification(
            &mut server,
            "textDocument/didSave",
            &json!({ "textDocument": { "uri": temp_uri } }),
        )
        .is_empty()
    );

    // didClose: Disk.java reloads from vfs; Temp.java is removed; invalid params ignored.
    assert!(
        !send_notification(
            &mut server,
            "textDocument/didClose",
            &json!({ "textDocument": { "uri": disk_uri } }),
        )
        .is_empty()
    );
    assert!(
        !send_notification(
            &mut server,
            "textDocument/didClose",
            &json!({ "textDocument": { "uri": temp_uri } }),
        )
        .is_empty()
    );
    assert!(send_notification(&mut server, "textDocument/didClose", &json!({})).is_empty());
}

#[test]
fn test_server_watched_files_and_config_updates() {
    let vfs = Arc::new(MemoryFileSystem::new());
    vfs.set_text("/ws/Open.java", "public class Open { int a = 1; }\n");
    vfs.set_text("/ws/Watched.java", "public class Watched { int w = 1; }\n");

    let mut server =
        LspServer::new(fast_options(), vfs, LspConfig::default()).expect("server with memory vfs");
    init_server(&mut server);

    let open_uri = "file:///ws/Open.java";
    let _ = open_doc(
        &mut server,
        open_uri,
        1,
        "public class Open { int a = 1; }\n",
    );

    // Open doc and non-Java file are skipped; touched == false returns empty.
    assert!(
        send_notification(
            &mut server,
            "workspace/didChangeWatchedFiles",
            &json!({
                "changes": [
                    { "uri": open_uri, "type": 2 },
                    { "uri": "file:///ws/README.md", "type": 1 },
                ]
            }),
        )
        .is_empty()
    );

    // CREATED (1), CHANGED (2), DELETED (3), unknown type (99), and invalid params.
    let watched_uri = "file:///ws/Watched.java";
    for typ in [1, 2, 3, 99] {
        let notifs = send_notification(
            &mut server,
            "workspace/didChangeWatchedFiles",
            &json!({ "changes": [{ "uri": watched_uri, "type": typ }] }),
        );
        assert!(!notifs.is_empty());
    }
    assert!(
        send_notification(&mut server, "workspace/didChangeWatchedFiles", &json!({})).is_empty()
    );

    // didChangeConfiguration: no-op, fast-path rebuild, java_home rebuild, and invalid settings.
    assert!(
        !send_notification(
            &mut server,
            "workspace/didChangeConfiguration",
            &json!({ "settings": {} }),
        )
        .is_empty()
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let cp_dir = tmp.path().join("cp");
    let src_dir = tmp.path().join("src");
    let fake_home = tmp.path().join("jdk");
    fs::create_dir_all(&cp_dir).expect("cp");
    fs::create_dir_all(&src_dir).expect("src");
    fs::create_dir_all(&fake_home).expect("jdk");

    assert!(
        !send_notification(
            &mut server,
            "workspace/didChangeConfiguration",
            &json!({
                "settings": {
                    "javaVersion": 21,
                    "classPath": [cp_dir],
                    "sourcePath": [src_dir],
                    "resolveDependencies": true,
                    "inMemoryOnly": true,
                }
            }),
        )
        .is_empty()
    );
    assert!(
        !send_notification(
            &mut server,
            "workspace/didChangeConfiguration",
            &json!({ "settings": { "javaHome": fake_home } }),
        )
        .is_empty()
    );
    assert!(
        send_notification(
            &mut server,
            "workspace/didChangeConfiguration",
            &json!({ "settings": "not-an-object" }),
        )
        .is_empty()
    );
}

#[test]
fn test_server_pull_diagnostics_and_range_formatting() {
    let mut server = make_fast_server();
    init_server(&mut server);

    let dog_uri = "file:///ws/Dog.java";
    let dog_src =
        "public class Dog {\n    int bark() {\n        int x=1+2;\n        return x;\n    }\n}\n";
    let _ = open_doc(&mut server, dog_uri, 1, dog_src);

    let diag_open = send_request(
        &mut server,
        10,
        "textDocument/diagnostic",
        &json!({ "textDocument": { "uri": dog_uri } }),
    );
    assert!(diag_open.error.is_none());
    assert_eq!(
        diag_open
            .result
            .as_ref()
            .and_then(|r| r.get("kind"))
            .and_then(Value::as_str),
        Some("full")
    );
    let diag_missing = send_request(
        &mut server,
        11,
        "textDocument/diagnostic",
        &json!({ "textDocument": { "uri": "file:///ws/Missing.java" } }),
    );
    assert!(diag_missing.error.is_none());

    let range_fmt = send_request(
        &mut server,
        12,
        "textDocument/rangeFormatting",
        &json!({
            "textDocument": { "uri": dog_uri },
            "range": { "start": { "line": 2, "character": 0 }, "end": { "line": 2, "character": 18 } },
            "options": { "tabSize": 4, "insertSpaces": true },
        }),
    );
    assert!(
        range_fmt
            .result
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
    );
    let range_fmt_missing = send_request(
        &mut server,
        13,
        "textDocument/rangeFormatting",
        &json!({
            "textDocument": { "uri": "file:///ws/Missing.java" },
            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } },
            "options": { "tabSize": 4, "insertSpaces": true },
        }),
    );
    assert_eq!(range_fmt_missing.result, Some(json!([])));
}

#[test]
fn test_server_outgoing_calls_and_type_subtypes() {
    let mut server = make_fast_server();
    init_server(&mut server);

    let animal_uri = "file:///ws/Animal.java";
    let animal_src = "public interface Animal {\n    int speak();\n}\n";
    let dog_uri = "file:///ws/Dog.java";
    let dog_src = "public class Dog implements Animal {\n    public int speak() {\n        return bark();\n    }\n    int bark() {\n        return 42;\n    }\n}\n";
    let _ = open_doc(&mut server, animal_uri, 1, animal_src);
    let _ = open_doc(&mut server, dog_uri, 1, dog_src);

    // Call hierarchy: prepare on Dog.speak -> outgoingCalls contains `bark`.
    let call_prep = send_request(
        &mut server,
        14,
        "textDocument/prepareCallHierarchy",
        &json!({
            "textDocument": { "uri": dog_uri },
            "position": { "line": 1, "character": 16 },
        }),
    );
    let call_item = call_prep
        .result
        .as_ref()
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned()
        .expect("call item");
    let outgoing = send_request(
        &mut server,
        15,
        "callHierarchy/outgoingCalls",
        &json!({ "item": call_item }),
    );
    assert!(
        outgoing
            .result
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|a| a
                .iter()
                .any(|c| c.pointer("/to/name").and_then(Value::as_str) == Some("bark"))),
        "outgoing={outgoing:?}"
    );

    // Type hierarchy: prepare on Animal -> subtypes contains `Dog`.
    let type_prep = send_request(
        &mut server,
        16,
        "textDocument/prepareTypeHierarchy",
        &json!({
            "textDocument": { "uri": animal_uri },
            "position": { "line": 0, "character": 18 },
        }),
    );
    let type_item = type_prep
        .result
        .as_ref()
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned()
        .expect("type item");
    let subtypes = send_request(
        &mut server,
        17,
        "typeHierarchy/subtypes",
        &json!({ "item": type_item }),
    );
    assert!(
        subtypes
            .result
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|a| a
                .iter()
                .any(|s| s.get("name").and_then(Value::as_str) == Some("Dog"))),
        "subtypes={subtypes:?}"
    );
}

// ---------------------------------------------------------------------------
// main.rs & RISTRETTO_M2_REPOSITORY child-process tests
// ---------------------------------------------------------------------------

#[test]
fn test_cli_version_and_help() {
    let bin = env!("CARGO_BIN_EXE_ristretto-lsp");

    let ver = Command::new(bin)
        .arg("--version")
        .output()
        .expect("version");
    assert!(ver.status.success());
    assert!(String::from_utf8_lossy(&ver.stdout).contains("ristretto-lsp"));

    let help = Command::new(bin).arg("--help").output().expect("help");
    assert!(help.status.success());
    let help_out = String::from_utf8_lossy(&help.stdout);
    assert!(help_out.contains("--stdio"));
    assert!(help_out.contains("--tcp"));

    let invalid = Command::new(bin)
        .arg("--unknown-flag")
        .output()
        .expect("invalid flag");
    assert_eq!(invalid.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("error:"));
}

#[test]
fn test_cli_m2_repository_discovery_and_flags() {
    let bin = env!("CARGO_BIN_EXE_ristretto-lsp");
    let tmp = tempfile::tempdir().expect("tempdir");
    let fake_jdk = tmp.path().join("fake_jdk");
    let fake_m2 = tmp.path().join("m2");
    let ws = tmp.path().join("ws");
    let extra_cp = tmp.path().join("extra_cp");
    let extra_src = tmp.path().join("extra_src");
    fs::create_dir_all(&fake_jdk).expect("jdk");
    fs::create_dir_all(&extra_cp).expect("extra_cp");
    fs::create_dir_all(&extra_src).expect("extra_src");
    fs::create_dir_all(ws.join("src/main/java")).expect("ws src");

    // Populate two valid empty JARs inside fake_m2 (regular + classifier).
    let jar_dir = fake_m2.join("com/local/demo/1.0.0");
    fs::create_dir_all(&jar_dir).expect("jar dir");
    fs::write(jar_dir.join("demo-1.0.0.jar"), EMPTY_ZIP).expect("write jar");
    fs::write(jar_dir.join("demo-1.0.0-shaded.jar"), EMPTY_ZIP).expect("write shaded jar");
    fs::write(ws.join("pom.xml"), M2_TEST_POM).expect("write pom");
    fs::write(ws.join("src/main/java/App.java"), "public class App {}\n").expect("App.java");

    let mut child = Command::new(bin)
        .arg("--stdio")
        .arg("--release")
        .arg("21")
        .arg("--java-home")
        .arg(fake_jdk)
        .arg("--classpath")
        .arg(extra_cp)
        .arg("--sourcepath")
        .arg(extra_src)
        .env("RISTRETTO_M2_REPOSITORY", fake_m2)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn ristretto-lsp");

    let mut stdin = BufWriter::new(child.stdin.take().expect("stdin"));
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
    let ws_uri = path_to_uri(&ws).expect("ws uri");

    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "rootUri": ws_uri.as_str(),
            "capabilities": {},
        },
    })
    .to_string();
    write_framed_raw(&mut stdin, &init).expect("write init");
    let raw_init = read_framed_message(&mut stdout)
        .expect("read init")
        .expect("init frame");
    let init_val: Value = serde_json::from_str(&raw_init).expect("parse init");
    assert_eq!(init_val.get("id"), Some(&json!(1)));

    let shut =
        json!({ "jsonrpc": "2.0", "id": 2, "method": "shutdown", "params": null }).to_string();
    write_framed_raw(&mut stdin, &shut).expect("write shut");
    let _ = read_framed_message(&mut stdout).expect("read shut");
    let exit = json!({ "jsonrpc": "2.0", "method": "exit", "params": null }).to_string();
    write_framed_raw(&mut stdin, &exit).expect("write exit");
    drop(stdin);

    let status = child.wait().expect("wait");
    assert!(status.success(), "expected exit 0, got {status}");
}

#[test]
fn test_cli_error_exit_codes() {
    let bin = env!("CARGO_BIN_EXE_ristretto-lsp");
    let tmp = tempfile::tempdir().expect("tempdir");

    // 1. Corrupt `lib/modules` under `--java-home` triggers LspServer::new startup failure.
    let bad_jdk = tmp.path().join("bad_jdk");
    fs::create_dir_all(bad_jdk.join("lib")).expect("mkdir lib");
    fs::write(bad_jdk.join("lib/modules"), b"not-a-valid-jimage").expect("write corrupt modules");
    let startup_err = Command::new(bin)
        .arg("--stdio")
        .arg("--java-home")
        .arg(bad_jdk)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run bad jdk");
    assert!(!startup_err.success());

    let empty_jdk = tmp.path().join("empty_jdk");
    fs::create_dir_all(&empty_jdk).expect("mkdir empty jdk");
    let empty_jdk_path = empty_jdk.as_path();

    // 2. Immediate EOF without shutdown -> Ok(1) exit code path.
    let no_shut = Command::new(bin)
        .arg("--stdio")
        .arg("--java-home")
        .arg(empty_jdk_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run eof");
    assert_eq!(no_shut.code(), Some(1));

    // 3. Malformed Content-Length frame -> Err(...) exit failure path.
    let mut bad_frame_child = Command::new(bin)
        .arg("--stdio")
        .arg("--java-home")
        .arg(empty_jdk_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn bad frame");
    if let Some(mut stdin) = bad_frame_child.stdin.take() {
        let _ = stdin.write_all(b"Content-Length: nope\r\n\r\n");
    }
    let bad_frame_status = bad_frame_child.wait().expect("wait bad frame");
    assert!(!bad_frame_status.success());

    // 4. Invalid `--tcp` address -> serve_tcp Err path.
    let bad_tcp = Command::new(bin)
        .arg("--tcp")
        .arg("127.0.0.1:99999")
        .arg("--java-home")
        .arg(empty_jdk_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run bad tcp");
    assert!(!bad_tcp.success());
}

#[test]
fn test_cli_tcp_transport() {
    let bin = env!("CARGO_BIN_EXE_ristretto-lsp");
    let tmp = tempfile::tempdir().expect("tempdir");
    let empty_jdk = tmp.path().join("empty_jdk");
    fs::create_dir_all(&empty_jdk).expect("mkdir empty jdk");

    let addr = pick_ephemeral_addr();
    let mut tcp_child = Command::new(bin)
        .arg("--tcp")
        .arg(addr.to_string())
        .arg("--java-home")
        .arg(empty_jdk)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn tcp");

    let stream = connect_with_retry(addr);
    let read_stream = stream.try_clone().expect("clone tcp");
    let mut reader = BufReader::new(read_stream);
    let mut writer = BufWriter::new(stream);
    run_framed_handshake(&mut reader, &mut writer);
    drop(writer);
    drop(reader);

    let tcp_status = tcp_child.wait().expect("wait tcp");
    assert!(tcp_status.success(), "expected exit 0, got {tcp_status}");
}
