//! Integration tests covering LSP completion, hover, signature help, and common feature utilities.

#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::assert_is_empty,
    clippy::expect_used,
    reason = "integration test helpers assert positions and protocol responses"
)]

use lsp_types::{CompletionResponse, Position, Uri};
use ristretto_compiler::{
    ClassPathIndex, CompilerOptions, FileId, SourceVersion, Span, TargetVersion, TextRange,
    Workspace,
};
use ristretto_lsp::features::common::{
    extract_javadoc, format_internal_name, ident_range_at, is_implicit_java_lang,
    short_type_display, span_to_location,
};
use ristretto_lsp::features::completion::{completions, import_insertion_line};
use ristretto_lsp::features::hover::format_method_signature;
use ristretto_lsp::{
    DocumentStore, LspConfig, LspServer, OutgoingMessage, PositionEncoding, RpcResponse,
};
use serde_json::{Value, json};
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, OnceLock};

fn shared_classpath() -> Option<(CompilerOptions, Arc<ClassPathIndex>)> {
    static CACHE: OnceLock<Option<(CompilerOptions, Arc<ClassPathIndex>)>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let jdk_home =
                ristretto_test_util::jdk::require_openjdk_25_home(&["javac"], &["lib/modules"]);
            let opts = CompilerOptions {
                java_home: jdk_home,
                source_version: SourceVersion::Java25,
                target_version: TargetVersion(SourceVersion::Java25),
                ..CompilerOptions::default()
            };
            let cp = Arc::new(ClassPathIndex::from_options(&opts).ok()?);
            cp.java_home()?;
            Some((opts, cp))
        })
        .clone()
}

fn make_server() -> Option<LspServer> {
    let (opts, cp) = shared_classpath()?;
    let mut server = LspServer::with_classpath(opts, cp, LspConfig::default());
    let resp = send_request(&mut server, 1, "initialize", &json!({ "capabilities": {} }));
    assert!(resp.error.is_none(), "initialize error: {resp:?}");
    let _ = send_notification(&mut server, "initialized", &json!({}));
    Some(server)
}

fn send_request(server: &mut LspServer, id: i64, method: &str, params: &Value) -> RpcResponse {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
    .to_string();
    let messages = server.handle_raw(&payload);
    messages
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

fn open_doc(server: &mut LspServer, uri: &str, text: &str) -> Vec<OutgoingMessage> {
    send_notification(
        server,
        "textDocument/didOpen",
        &json!({
            "textDocument": {
                "uri": uri,
                "languageId": "java",
                "version": 1,
                "text": text,
            }
        }),
    )
}

fn byte_to_lsp_pos(src: &str, byte_offset: usize) -> (u32, u32) {
    let prefix = src.get(..byte_offset).expect("valid byte offset");
    let line = u32::try_from(prefix.bytes().filter(|&b| b == b'\n').count()).expect("line u32");
    let line_start = prefix.rfind('\n').map_or(0, |idx| idx + 1);
    let col_slice = src.get(line_start..byte_offset).expect("valid line slice");
    let character = u32::try_from(col_slice.encode_utf16().count()).expect("char u32");
    (line, character)
}

fn pos_of(src: &str, needle: &str) -> (u32, u32) {
    let offset = src.find(needle).expect("needle in source");
    byte_to_lsp_pos(src, offset)
}

fn pos_after(src: &str, needle: &str) -> (u32, u32) {
    let offset = src.find(needle).expect("needle in source") + needle.len();
    byte_to_lsp_pos(src, offset)
}

fn pos_in(src: &str, context: &str, target: &str) -> (u32, u32) {
    let ctx_off = src.find(context).expect("context in source");
    let rel_off = context.find(target).expect("target in context");
    byte_to_lsp_pos(src, ctx_off + rel_off)
}

fn request_completion(server: &mut LspServer, id: i64, uri: &str, pos: (u32, u32)) -> Value {
    let resp = send_request(
        server,
        id,
        "textDocument/completion",
        &json!({
            "textDocument": { "uri": uri },
            "position": { "line": pos.0, "character": pos.1 },
        }),
    );
    assert!(resp.error.is_none(), "completion error: {resp:?}");
    resp.result.unwrap_or(Value::Null)
}

fn completion_items(result: &Value) -> &[Value] {
    result
        .get("items")
        .and_then(Value::as_array)
        .or_else(|| result.as_array())
        .map_or(&[], Vec::as_slice)
}

fn find_item<'a>(items: &'a [Value], label: &str) -> Option<&'a Value> {
    items
        .iter()
        .find(|item| item.get("label").and_then(Value::as_str) == Some(label))
}

fn request_hover(server: &mut LspServer, id: i64, uri: &str, pos: (u32, u32)) -> Option<String> {
    let resp = send_request(
        server,
        id,
        "textDocument/hover",
        &json!({
            "textDocument": { "uri": uri },
            "position": { "line": pos.0, "character": pos.1 },
        }),
    );
    assert!(resp.error.is_none(), "hover error: {resp:?}");
    resp.result
        .as_ref()
        .and_then(|r| r.get("contents"))
        .and_then(|c| c.get("value"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn assert_hover(server: &mut LspServer, id: i64, uri: &str, pos: (u32, u32), expected: &str) {
    let md = request_hover(server, id, uri, pos).expect("expected hover result");
    assert!(md.contains(expected), "expected `{expected}` in `{md}`");
}

fn request_signature(server: &mut LspServer, id: i64, uri: &str, pos: (u32, u32)) -> Option<Value> {
    let resp = send_request(
        server,
        id,
        "textDocument/signatureHelp",
        &json!({
            "textDocument": { "uri": uri },
            "position": { "line": pos.0, "character": pos.1 },
        }),
    );
    assert!(resp.error.is_none(), "signatureHelp error: {resp:?}");
    resp.result.filter(|v| !v.is_null())
}

fn signature_labels(sig_help: &Value) -> Vec<&str> {
    sig_help
        .get("signatures")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |arr| {
            arr.iter()
                .filter_map(|s| s.get("label").and_then(Value::as_str))
                .collect()
        })
}

#[test]
fn test_common_utilities_and_javadoc_extraction() {
    assert_eq!(format_internal_name("java/lang/String"), "java.lang.String");
    assert_eq!(format_internal_name("pkg/Outer$Inner"), "pkg.Outer.Inner");

    assert!(is_implicit_java_lang("java.lang.String"));
    assert!(!is_implicit_java_lang("java.lang.reflect.Method"));
    assert!(!is_implicit_java_lang("java.util.List"));

    assert_eq!(short_type_display("java.lang.String"), "String");
    assert_eq!(
        short_type_display("java.lang.reflect.Method"),
        "java.lang.reflect.Method"
    );
    assert_eq!(short_type_display("java.util.List"), "java.util.List");
    assert_eq!(short_type_display("int"), "int");

    assert_eq!(
        ident_range_at("foo$bar_1 + 2", 3),
        Some(TextRange::new(0, 9))
    );
    assert_eq!(ident_range_at("  +  ", 2), None);
    assert_eq!(ident_range_at("abc", 100), Some(TextRange::new(0, 3)));

    // Mid-codepoint offset inside 2-byte UTF-8 `'é'` exercises backward char-boundary adjustment.
    let utf8_src = "int café = 1;";
    let mid_eacute = u32::try_from(utf8_src.find('é').expect("eacute") + 1).expect("u32");
    let ident_span = ident_range_at(utf8_src, mid_eacute).expect("ident range");
    assert_eq!(ident_span.slice(utf8_src), Some("café"));

    let src = "/**\n *\n * Class summary line.\n *NoSpace line.\n   Plain line without star.\n *\n */\n@Deprecated\npublic class DocDemo {\n    /** Detached doc comment. */\n    int separator = 0;\n    int undocumented = 1;\n\n    /**\n     * Field docs.\n     */\n    public int documented = 2;\n}\n";
    let mut docs = DocumentStore::new();
    let uri = Uri::from_str("file:///workspace/DocDemo.java").expect("uri");
    let path = docs.open(uri.clone(), 1, src.to_string());

    let mut ws = Workspace::with_classpath(
        CompilerOptions::default(),
        Arc::new(ClassPathIndex::empty()),
    );
    ws.set_file(path.clone(), src);
    let analysis = ws.analysis();
    let fid = analysis.file_id(&path).expect("file id");

    assert!(span_to_location(&analysis, &docs, Span::SYNTHETIC, PositionEncoding::Utf16).is_none());
    assert!(
        span_to_location(
            &analysis,
            &docs,
            Span::offsets(FileId(999), 0, 1),
            PositionEncoding::Utf16
        )
        .is_none()
    );
    let loc = span_to_location(
        &analysis,
        &docs,
        Span::offsets(fid, 0, 3),
        PositionEncoding::Utf16,
    )
    .expect("valid location");
    assert_eq!(loc.uri, uri);

    let cls_off = u32::try_from(src.find("public class DocDemo").expect("class")).expect("u32");
    let doc = extract_javadoc(&analysis, fid, cls_off).expect("class javadoc");
    assert_eq!(
        doc,
        "Class summary line.\nNoSpace line.\nPlain line without star."
    );

    let undoc_off = u32::try_from(src.find("int undocumented").expect("undoc")).expect("u32");
    assert_eq!(extract_javadoc(&analysis, fid, undoc_off), None);
    assert_eq!(extract_javadoc(&analysis, FileId(999), 0), None);
}

#[test]
fn test_completion_imports_and_packages() {
    let Some(mut server) = make_server() else {
        return;
    };

    let imp_cases = [
        (
            "file:///workspace/ImpTop.java",
            "import ja\n",
            "import ja",
            "java",
        ),
        (
            "file:///workspace/ImpSub.java",
            "import java.ut\n",
            "import java.ut",
            "util",
        ),
        (
            "file:///workspace/ImpCls.java",
            "import java.util.Arr\n",
            "import java.util.Arr",
            "ArrayList",
        ),
        (
            "file:///workspace/ImpStatic.java",
            "import static java.lang.Ma\n",
            "import static java.lang.Ma",
            "Math",
        ),
    ];
    for (idx, (uri, src, needle, expected)) in imp_cases.into_iter().enumerate() {
        let _ = open_doc(&mut server, uri, src);
        let id = i64::try_from(idx + 10).expect("id");
        let resp = request_completion(&mut server, id, uri, pos_after(src, needle));
        assert!(find_item(completion_items(&resp), expected).is_some());
    }

    let empty_uri = "file:///workspace/ImpEmpty.java";
    let empty_src = "import java.util.\n";
    let _ = open_doc(&mut server, empty_uri, empty_src);
    let r_empty = request_completion(
        &mut server,
        15,
        empty_uri,
        pos_after(empty_src, "import java.util."),
    );
    let empty_items = completion_items(&r_empty);
    assert!(find_item(empty_items, "concurrent").is_some());
    assert!(find_item(empty_items, "ArrayList").is_some());

    // Package chain dot completion vs. local variable shadowing package name `java`.
    let pkg_uri = "file:///workspace/PkgDot.java";
    let pkg_src = r#"public class PkgDot {
    void pkgChain() {
        java.util.List<?> x = null;
    }
    void shadowedLocal() {
        String java = "hello";
        int n = java.length();
    }
}
"#;
    let _ = open_doc(&mut server, pkg_uri, pkg_src);
    let r_pkg = request_completion(&mut server, 16, pkg_uri, pos_after(pkg_src, "java.util."));
    assert!(find_item(completion_items(&r_pkg), "List").is_some());

    let r_loc = request_completion(&mut server, 17, pkg_uri, pos_after(pkg_src, "java.len"));
    assert!(find_item(completion_items(&r_loc), "length").is_some());
}

#[test]
fn test_completion_dot_members_and_arrays() {
    let Some(mut server) = make_server() else {
        return;
    };

    let _ = open_doc(
        &mut server,
        "file:///workspace/demo/BaseMember.java",
        r#"package demo;
public class BaseMember {
    public int baseField = 1;
    public String zeroArg() { return "ok"; }
    public int oneArg(int v) { return v; }
    public static int staticOnlyMethod() { return 7; }
}
"#,
    );

    let dot_uri = "file:///workspace/demo/DotMembers.java";
    let dot_src = "package demo;\npublic class DotMembers extends BaseMember {\n    void run() {\n        BaseMember bm = new BaseMember();\n        int f = bm.baseField;\n        int o = bm.oneArg(1);\n        int s = super.baseField;\n        int st = BaseMember.staticOnlyMethod();\n        int[] arr = new int[3];\n        int n = arr.length;\n    }\n}\n";
    let _ = open_doc(&mut server, dot_uri, dot_src);

    let r_inst = request_completion(&mut server, 20, dot_uri, pos_after(dot_src, "bm."));
    let inst_items = completion_items(&r_inst);
    assert!(find_item(inst_items, "baseField").is_some());
    assert_eq!(
        find_item(inst_items, "zeroArg")
            .and_then(|i| i.get("insertText"))
            .and_then(Value::as_str),
        Some("zeroArg()")
    );
    assert_eq!(
        find_item(inst_items, "oneArg")
            .and_then(|i| i.get("insertText"))
            .and_then(Value::as_str),
        Some("oneArg($0)")
    );

    let r_pref = request_completion(&mut server, 21, dot_uri, pos_after(dot_src, "bm.one"));
    assert!(find_item(completion_items(&r_pref), "oneArg").is_some());

    let r_super = request_completion(&mut server, 22, dot_uri, pos_after(dot_src, "super."));
    assert!(find_item(completion_items(&r_super), "baseField").is_some());

    let r_static = request_completion(&mut server, 23, dot_uri, pos_after(dot_src, "BaseMember."));
    let static_items = completion_items(&r_static);
    assert!(find_item(static_items, "staticOnlyMethod").is_some());
    assert!(find_item(static_items, "baseField").is_none());

    let r_arr = request_completion(&mut server, 24, dot_uri, pos_after(dot_src, "arr."));
    assert_eq!(completion_items(&r_arr).len(), 1);
    assert!(find_item(completion_items(&r_arr), "length").is_some());

    let r_arr_pref = request_completion(&mut server, 25, dot_uri, pos_after(dot_src, "arr.len"));
    assert!(find_item(completion_items(&r_arr_pref), "length").is_some());
}

#[test]
fn test_completion_dot_fallback_type_resolution() {
    let Some(mut server) = make_server() else {
        return;
    };

    let _ = open_doc(
        &mut server,
        "file:///workspace/other/ImportedUtil.java",
        "package other;\npublic class ImportedUtil {\n    public static int importedStatic(int x) { return x; }\n}\n",
    );
    let _ = open_doc(
        &mut server,
        "file:///workspace/demo/SamePkgUtil.java",
        "package demo;\npublic class SamePkgUtil {\n    public static int samePkgStatic() { return 1; }\n}\n",
    );

    // Non-expression positions exercise `resolve_type_by_name`: FQN, java.lang, import, same package, unknown.
    let fb_uri = "file:///workspace/demo/DotFallback.java";
    let fb_src = "package demo;\nimport other.ImportedUtil;\npublic class DotFallback {\n    java.lang.Math. f1;\n    Integer. f2;\n    ImportedUtil. f3;\n    SamePkgUtil. f4;\n    CompletelyUnknownType. f5;\n}\n";
    let _ = open_doc(&mut server, fb_uri, fb_src);

    let r_fqn = request_completion(
        &mut server,
        26,
        fb_uri,
        pos_after(fb_src, "java.lang.Math."),
    );
    assert!(find_item(completion_items(&r_fqn), "abs").is_some());

    let r_jlang = request_completion(&mut server, 27, fb_uri, pos_after(fb_src, "Integer."));
    assert!(find_item(completion_items(&r_jlang), "parseInt").is_some());

    let r_imp = request_completion(&mut server, 28, fb_uri, pos_after(fb_src, "ImportedUtil."));
    assert!(find_item(completion_items(&r_imp), "importedStatic").is_some());

    let r_pkg = request_completion(&mut server, 29, fb_uri, pos_after(fb_src, "SamePkgUtil."));
    assert!(find_item(completion_items(&r_pkg), "samePkgStatic").is_some());

    let r_unk = request_completion(
        &mut server,
        30,
        fb_uri,
        pos_after(fb_src, "CompletelyUnknownType."),
    );
    assert!(completion_items(&r_unk).is_empty());
}

const SCOPE_DEMO_SRC: &str = r#"package demo;

import java.util.ArrayList;
import other.ExtraClass;

public class ScopeDemo {
    private int memberField = 1;

    int memberMethod(int paramVal) {
        int beforeLocal = paramVal;
        int _ = 99;
        int probe = beforeLocal;
        int afterLocal = 42;
        return probe + afterLocal;
    }

    void secondMethod() {
        int otherMethodLocal = 5;
        int u = otherMethodLocal;
    }

    void prefixProbes() {
        String p1 = "Ex";
        String p2 = "St";
        String p3 = "ArrayL";
        String p4 = "LinkedHash";
    }
}
"#;

#[test]
fn test_completion_general_scope_and_auto_imports() {
    let Some(mut server) = make_server() else {
        return;
    };

    let _ = open_doc(
        &mut server,
        "file:///workspace/other/ExtraTypes.java",
        "package other;\npublic class ExtraClass {}\ninterface ExtraInterface {}\nenum ExtraEnum { A }\nrecord ExtraRecord(int v) {}\n@interface ExtraAnno {}\n",
    );

    let scope_uri = "file:///workspace/demo/ScopeDemo.java";
    let scope_src = SCOPE_DEMO_SRC;
    let _ = open_doc(&mut server, scope_uri, scope_src);

    let r_empty = request_completion(
        &mut server,
        40,
        scope_uri,
        pos_of(scope_src, "int probe = beforeLocal;"),
    );
    let empty_items = completion_items(&r_empty);
    assert!(find_item(empty_items, "beforeLocal").is_some());
    assert!(find_item(empty_items, "paramVal").is_some());
    assert!(find_item(empty_items, "afterLocal").is_none());
    assert!(find_item(empty_items, "otherMethodLocal").is_none());
    assert!(find_item(empty_items, "_").is_none());
    assert!(find_item(empty_items, "memberField").is_some());
    assert!(find_item(empty_items, "memberMethod").is_some());
    assert!(find_item(empty_items, "String").is_some());
    assert!(find_item(empty_items, "when").is_some());
    assert!(find_item(empty_items, "sealed").is_some());

    let r_ex = request_completion(&mut server, 41, scope_uri, pos_after(scope_src, "\"Ex"));
    let ex_items = completion_items(&r_ex);
    assert!(
        find_item(ex_items, "ExtraClass")
            .expect("ExtraClass")
            .get("additionalTextEdits")
            .is_none()
    );
    assert!(
        find_item(ex_items, "ExtraInterface")
            .expect("ExtraInterface")
            .get("additionalTextEdits")
            .is_some()
    );
    assert!(find_item(ex_items, "ExtraEnum").is_some());
    assert!(find_item(ex_items, "ExtraRecord").is_some());
    assert!(find_item(ex_items, "ExtraAnno").is_some());

    // 2-char prefix `St` exceeds 40 classpath candidates -> `isIncomplete: true`.
    let r_st = request_completion(&mut server, 42, scope_uri, pos_after(scope_src, "\"St"));
    assert_eq!(
        r_st.get("isIncomplete").and_then(Value::as_bool),
        Some(true)
    );
    assert!(find_item(completion_items(&r_st), "String").is_some());

    let r_arr = request_completion(&mut server, 43, scope_uri, pos_after(scope_src, "\"ArrayL"));
    assert!(
        find_item(completion_items(&r_arr), "ArrayList")
            .expect("ArrayList")
            .get("additionalTextEdits")
            .is_none()
    );

    let r_lhm = request_completion(
        &mut server,
        44,
        scope_uri,
        pos_after(scope_src, "\"LinkedHash"),
    );
    assert!(
        find_item(completion_items(&r_lhm), "LinkedHashMap")
            .expect("LinkedHashMap")
            .get("additionalTextEdits")
            .is_some()
    );
}

#[test]
fn test_completion_callable_scopes_and_direct_api() {
    let Some(mut server) = make_server() else {
        return;
    };

    let uri = "file:///workspace/demo/Callables.java";
    let src = "package demo;\n\nimport java.util.List;\nimport java.util.Map;\n\npublic class Callables {\n    public Callables(int ctorParam) {\n        int ctorLocal = ctorParam;\n        int ctorUse = ctorLocal;\n    }\n    {\n        int initLocal = 7;\n        int initUse = initLocal;\n    }\n    static class Nested {\n        void nm() {\n            int nestedLocal = 3;\n            int u = nestedLocal;\n        }\n    }\n}\n";
    let _ = open_doc(&mut server, uri, src);
    let _ = open_doc(
        &mut server,
        "file:///workspace/demo/PkgOnly.java",
        "package demo;\n\nclass PkgOnly {}\n",
    );
    let _ = open_doc(
        &mut server,
        "file:///workspace/BareClass.java",
        "class BareClass {}\n",
    );

    let r_ctor = request_completion(
        &mut server,
        45,
        uri,
        pos_of(src, "int ctorUse = ctorLocal;"),
    );
    assert!(find_item(completion_items(&r_ctor), "ctorLocal").is_some());

    let r_init = request_completion(
        &mut server,
        46,
        uri,
        pos_of(src, "int initUse = initLocal;"),
    );
    assert!(find_item(completion_items(&r_init), "initLocal").is_some());

    let r_nest = request_completion(&mut server, 47, uri, pos_of(src, "int u = nestedLocal;"));
    assert!(find_item(completion_items(&r_nest), "nestedLocal").is_some());

    let analysis = server.workspace().analysis();
    let missing = completions(
        &analysis,
        FileId(9999),
        Position::new(0, 0),
        SourceVersion::Java25,
        PositionEncoding::Utf16,
    );
    assert!(matches!(missing, CompletionResponse::Array(v) if v.is_empty()));

    let fid = analysis
        .file_id(Path::new("/workspace/demo/Callables.java"))
        .expect("fid");
    let (line, ch) = pos_of(src, "int ctorUse = ctorLocal;");
    let j8_items = match completions(
        &analysis,
        fid,
        Position::new(line, ch),
        SourceVersion::Java8,
        PositionEncoding::Utf16,
    ) {
        CompletionResponse::List(list) => list.items,
        CompletionResponse::Array(items) => items,
    };
    assert!(j8_items.iter().any(|i| i.label == "class"));
    assert!(!j8_items.iter().any(|i| i.label == "var"));
    assert!(!j8_items.iter().any(|i| i.label == "record"));
    assert!(!j8_items.iter().any(|i| i.label == "when"));

    assert_eq!(
        import_insertion_line(
            analysis.file(fid).expect("sf"),
            analysis.unit(fid).expect("u")
        ),
        4
    );
    let pkg_fid = analysis
        .file_id(Path::new("/workspace/demo/PkgOnly.java"))
        .expect("pkg fid");
    assert_eq!(
        import_insertion_line(
            analysis.file(pkg_fid).expect("sf"),
            analysis.unit(pkg_fid).expect("u")
        ),
        1
    );
    let bare_fid = analysis
        .file_id(Path::new("/workspace/BareClass.java"))
        .expect("bare fid");
    assert_eq!(
        import_insertion_line(
            analysis.file(bare_fid).expect("sf"),
            analysis.unit(bare_fid).expect("u")
        ),
        0
    );
}

#[test]
fn test_completion_type_kinds_compact_source_and_modular() {
    let Some(mut server) = make_server() else {
        return;
    };

    let kinds_uri = "file:///workspace/demo/CallableKinds.java";
    let kinds_src = "package demo;\n\npublic interface CallableKinds {\n    default int dm(int ip) {\n        int iloc = ip;\n        return iloc;\n    }\n}\n\nenum EnumCallable {\n    ONE;\n    int em(int ep) {\n        int eloc = ep;\n        return eloc;\n    }\n}\n\n@interface AnnoCallable {\n    int val() default 0;\n}\n\nrecord RecCallable(int rx) {\n    public RecCallable {\n        int rloc = rx;\n        int ruse = rloc;\n    }\n}\n";
    let _ = open_doc(&mut server, kinds_uri, kinds_src);

    let r_iface = request_completion(
        &mut server,
        50,
        kinds_uri,
        pos_of(kinds_src, "return iloc;"),
    );
    assert!(find_item(completion_items(&r_iface), "iloc").is_some());

    let r_enum = request_completion(
        &mut server,
        51,
        kinds_uri,
        pos_of(kinds_src, "return eloc;"),
    );
    assert!(find_item(completion_items(&r_enum), "eloc").is_some());

    let r_anno = request_completion(&mut server, 52, kinds_uri, pos_of(kinds_src, "int val()"));
    assert!(!completion_items(&r_anno).is_empty());

    let r_rec = request_completion(
        &mut server,
        53,
        kinds_uri,
        pos_of(kinds_src, "int ruse = rloc;"),
    );
    assert!(find_item(completion_items(&r_rec), "rloc").is_some());

    // Error TypeDecl in ordinary compilation unit.
    let err_uri = "file:///workspace/demo/ErrTypeDecl.java";
    let err_src = "package demo;\npublic 123;\n";
    let _ = open_doc(&mut server, err_uri, err_src);
    let r_err = request_completion(&mut server, 54, err_uri, pos_of(err_src, "123"));
    assert!(!completion_items(&r_err).is_empty());

    // Java 25 compact source file: implicit `java.util` / `java.io` classes + implicit enclosing members.
    let compact_uri = "file:///workspace/CompactComp.java";
    let compact_src = r#"int compactField = 10;

void compactHelper() {}

void main() {
    int localVal = compactField;
    String p = "Ar";
}
"#;
    let _ = open_doc(&mut server, compact_uri, compact_src);
    let r_compact = request_completion(
        &mut server,
        55,
        compact_uri,
        pos_of(compact_src, "String p = \"Ar\";"),
    );
    let c_items = completion_items(&r_compact);
    assert!(find_item(c_items, "localVal").is_some());
    assert!(find_item(c_items, "compactField").is_some());
    assert!(find_item(c_items, "compactHelper").is_some());
    assert!(find_item(c_items, "ArrayList").is_some());
    assert!(find_item(c_items, "BufferedReader").is_some());

    // Modular compilation unit (`module-info.java`).
    let mod_uri = "file:///workspace/module-info.java";
    let mod_src = "module demo.mod {\n    requires java.base;\n}\n";
    let _ = open_doc(&mut server, mod_uri, mod_src);
    let r_mod = request_completion(&mut server, 56, mod_uri, pos_of(mod_src, "requires"));
    assert!(!completion_items(&r_mod).is_empty());
}

const HOVER_DECLS_SRC: &str = r#"package demo;

import java.io.Serializable;

/**
 * Abstract generic container.
 */
public abstract class HoverDecls<K, V> extends Number implements Serializable, Cloneable {
    public static final int PUB_CONST = 1;
    protected int protField = 2;
    private int privField = 3;
    int pkgField = 4;

    public HoverDecls(int initialCap) {}

    /** Package ctor. */
    HoverDecls() {}

    public static final String joinAll(int count, String... items) {
        int localVal = count;
        return "" + localVal;
    }

    protected abstract void abstractHook(int hookArg);
    private void privateHelper() {}
    void packageHelper() {}
}
"#;

#[test]
fn test_hover_class_field_and_method_declarations() {
    let Some(mut server) = make_server() else {
        return;
    };

    let uri = "file:///workspace/demo/HoverDecls.java";
    let src = HOVER_DECLS_SRC;
    let _ = open_doc(&mut server, uri, src);

    let cls_md = request_hover(
        &mut server,
        60,
        uri,
        pos_in(src, "class HoverDecls<K, V>", "HoverDecls"),
    )
    .expect("class hover");
    assert!(cls_md.contains(
        "public abstract class demo.HoverDecls<K, V> extends java.lang.Number implements java.io.Serializable, java.lang.Cloneable"
    ));
    assert!(cls_md.contains("Abstract generic container."));

    let cases = [
        (
            pos_of(src, "PUB_CONST"),
            "public static final int demo.HoverDecls.PUB_CONST",
        ),
        (
            pos_of(src, "protField"),
            "protected int demo.HoverDecls.protField",
        ),
        (
            pos_of(src, "privField"),
            "private int demo.HoverDecls.privField",
        ),
        (pos_of(src, "pkgField"), "int demo.HoverDecls.pkgField"),
        (
            pos_in(src, "public HoverDecls(int initialCap)", "HoverDecls"),
            "public demo.HoverDecls(int initialCap)",
        ),
        (
            pos_of(src, "joinAll"),
            "public static final java.lang.String demo.HoverDecls.joinAll(int count, java.lang.String... items)",
        ),
        (
            pos_of(src, "abstractHook"),
            "protected abstract void demo.HoverDecls.abstractHook(int hookArg)",
        ),
        (
            pos_of(src, "privateHelper"),
            "private void demo.HoverDecls.privateHelper()",
        ),
        (
            pos_of(src, "packageHelper"),
            "void demo.HoverDecls.packageHelper()",
        ),
        (pos_of(src, "localVal"), "int localVal"),
    ];
    for (idx, (pos, expected)) in cases.into_iter().enumerate() {
        let id = i64::try_from(idx + 61).expect("id");
        assert_hover(&mut server, id, uri, pos, expected);
    }

    let pkg_ctor = request_hover(
        &mut server,
        75,
        uri,
        pos_in(src, "HoverDecls() {}", "HoverDecls"),
    )
    .expect("pkg ctor");
    assert!(pkg_ctor.contains("demo.HoverDecls()"));
    assert!(pkg_ctor.contains("Package ctor."));
}

#[test]
fn test_hover_nested_type_kinds_and_binary_signatures() {
    let Some(mut server) = make_server() else {
        return;
    };

    let uri = "file:///workspace/demo/HoverKinds.java";
    let src = "package demo;\n\nimport java.io.Serializable;\n\npublic class HoverKinds {\n    public final class NestedFinal {}\n\n    public interface SubIface extends Serializable, Cloneable {\n        void ifaceMethod(int ifaceParam);\n    }\n\n    public enum ColorKind {\n        /** Red color. */\n        RED,\n        BLUE\n    }\n\n    public @interface TagAnno {\n        int weight() default 1;\n    }\n\n    public record PairRec(int left, String right) implements Serializable {}\n}\n";
    let _ = open_doc(&mut server, uri, src);

    assert!(
        request_hover(&mut server, 72, uri, pos_of(src, "NestedFinal"))
            .expect("final")
            .contains("public final class demo.HoverKinds.NestedFinal")
    );
    assert!(request_hover(&mut server, 73, uri, pos_of(src, "SubIface")).expect("iface").contains(
        "public interface demo.HoverKinds.SubIface extends java.io.Serializable, java.lang.Cloneable"
    ));

    let iface_m =
        request_hover(&mut server, 74, uri, pos_of(src, "ifaceMethod")).expect("iface method");
    assert!(!iface_m.contains("abstract"), "iface_m={iface_m}");

    // Bodyless interface method parameter hits AST fallback `find_member_param_hover`.
    let iface_p =
        request_hover(&mut server, 75, uri, pos_of(src, "ifaceParam")).expect("iface param");
    assert!(iface_p.contains("int ifaceParam"));

    assert!(
        request_hover(&mut server, 76, uri, pos_of(src, "ColorKind"))
            .expect("enum")
            .contains("public enum demo.HoverKinds.ColorKind")
    );
    assert!(
        request_hover(&mut server, 77, uri, pos_of(src, "RED"))
            .expect("RED")
            .contains("Red color.")
    );
    assert!(
        request_hover(&mut server, 78, uri, pos_of(src, "TagAnno"))
            .expect("anno")
            .contains("public @interface demo.HoverKinds.TagAnno")
    );
    assert!(request_hover(&mut server, 79, uri, pos_of(src, "PairRec")).expect("record").contains(
        "public record demo.HoverKinds.PairRec(int left, java.lang.String right) implements java.io.Serializable"
    ));

    // Binary JDK varargs method without parameter names (`format_method_signature` fallback branch).
    let analysis = server.workspace().analysis();
    let str_cls = analysis
        .symbols()
        .get_class("java/lang/String")
        .expect("String");
    let fmt_m = str_cls
        .methods
        .iter()
        .find(|m| m.name == "format" && m.is_varargs())
        .expect("String.format");
    let bin_sig = format_method_signature(&str_cls, fmt_m);
    assert!(bin_sig.contains("..."), "bin_sig={bin_sig}");
    assert!(
        bin_sig.contains("java.lang.String.format"),
        "bin_sig={bin_sig}"
    );
}

const DOC_TARGET_SRC: &str = r#"package demo;

/**
 * Target class documentation.
 */
public class DocTarget {
    public static int STATIC_COUNT = 5;
    public String tag = "ok";
    public String greet(String who) { return who; }
}
"#;

const HOVER_EXPRS_SRC: &str = r#"package demo;

import java.util.List;
import java.util.*;
import java.util.function.Function;

public class HoverExprs extends DocTarget {
    void exercise(int[] arr) {
        DocTarget localObj = new DocTarget();
        String t = localObj.tag;
        String g = localObj.greet("hi");
        Function<String, String> ref = localObj::greet;
        int sc = DocTarget.STATIC_COUNT;
        java.lang.System.out.println(t + g + sc + ref);
        int len = arr.length;
        int sum = 10 + 20;
        String lit = "literal";
    }
}
"#;

#[test]
fn test_hover_type_uses_imports_and_expressions() {
    let Some(mut server) = make_server() else {
        return;
    };

    let _ = open_doc(
        &mut server,
        "file:///workspace/demo/DocTarget.java",
        DOC_TARGET_SRC,
    );

    let uri = "file:///workspace/demo/HoverExprs.java";
    let src = HOVER_EXPRS_SRC;
    let _ = open_doc(&mut server, uri, src);

    let hdr_use = request_hover(
        &mut server,
        80,
        uri,
        pos_in(src, "extends DocTarget", "DocTarget"),
    )
    .expect("header type use");
    assert!(hdr_use.contains("public class demo.DocTarget"));
    assert!(hdr_use.contains("Target class documentation."));

    let hover_cases = [
        (
            pos_in(src, "DocTarget localObj", "DocTarget"),
            "public class demo.DocTarget",
        ),
        (
            pos_in(src, "import java.util.List;", "List"),
            "interface java.util.List",
        ),
        (
            pos_in(src, "import java.util.*;", "util"),
            "package java.util",
        ),
        (pos_in(src, "localObj.tag", "tag"), "demo.DocTarget.tag"),
        (
            pos_in(src, "localObj.greet(\"hi\")", "greet"),
            "demo.DocTarget.greet",
        ),
        (pos_in(src, "println(t + g", "t +"), "java.lang.String t"),
        (
            pos_in(src, "DocTarget.STATIC_COUNT", "DocTarget"),
            "Target class documentation.",
        ),
        (
            pos_in(src, "java.lang.System.out", "System"),
            "java.lang.System",
        ),
        (pos_in(src, "java.lang.System.out", "java"), "package java"),
        (
            pos_in(src, "java.lang.System.out", "out"),
            "java.lang.System.out",
        ),
        (pos_in(src, "arr.length", "length"), "final int length"),
        (pos_of(src, "10 + 20"), "int"),
        (pos_of(src, "\"literal\""), "java.lang.String"),
    ];
    for (idx, (pos, expected)) in hover_cases.into_iter().enumerate() {
        let id = i64::try_from(idx + 81).expect("id");
        assert_hover(&mut server, id, uri, pos, expected);
    }

    // Method reference target span is a method span (not a class `name_span`).
    let _ = request_hover(
        &mut server,
        95,
        uri,
        pos_in(src, "localObj::greet", "greet"),
    );
    assert!(request_hover(&mut server, 96, uri, (1, 0)).is_none());
}

#[test]
fn test_hover_ast_fallbacks_compact_and_modular() {
    let Some(mut server) = make_server() else {
        return;
    };

    let fb_uri = "file:///workspace/demo/HoverFallbacks.java";
    let fb_src = "package demo;\n\npublic 123;\n\nclass DupKind {}\nrecord DupKind(int recComp) {}\n\nclass CtorDupParam {\n    CtorDupParam(int dupP, int dupP) {}\n}\n\nenum EmptyEnum { A }\n@interface EmptyAnno { int v() default 0; }\n\n";
    let _ = open_doc(&mut server, fb_uri, fb_src);

    let rec_comp = request_hover(&mut server, 96, fb_uri, pos_of(fb_src, "recComp"))
        .expect("record component hover");
    assert!(
        rec_comp.contains("int") && rec_comp.contains("recComp"),
        "rec_comp={rec_comp}"
    );

    let dup_ctor = request_hover(
        &mut server,
        97,
        fb_uri,
        pos_in(fb_src, ", int dupP)", "dupP"),
    )
    .expect("ctor param fallback hover");
    assert!(dup_ctor.contains("int dupP"), "dup_ctor={dup_ctor}");

    // Trailing blank line sweeps all `TypeDecl` / `MemberDecl` variants returning `None`.
    assert!(request_hover(&mut server, 98, fb_uri, (13, 0)).is_none());

    let compact_uri = "file:///workspace/CompactHover.java";
    let compact_src = "void compactFn(int cp, int cp) {}\nvoid main() {}\n\n";
    let _ = open_doc(&mut server, compact_uri, compact_src);
    let compact_p = request_hover(
        &mut server,
        99,
        compact_uri,
        pos_in(compact_src, ", int cp)", "cp"),
    )
    .expect("compact source param hover");
    assert!(compact_p.contains("int cp"), "compact_p={compact_p}");
    assert!(request_hover(&mut server, 100, compact_uri, (2, 0)).is_none());

    let mod_uri = "file:///workspace/module-info.java";
    let _ = open_doc(
        &mut server,
        mod_uri,
        "module hover.mod {\n    requires java.base;\n}\n",
    );
    assert!(request_hover(&mut server, 101, mod_uri, (1, 0)).is_none());
}

#[test]
fn test_signature_help_constructors() {
    let Some(mut server) = make_server() else {
        return;
    };

    let _ = open_doc(
        &mut server,
        "file:///workspace/DefaultPkgBox.java",
        "public class DefaultPkgBox {\n    public DefaultPkgBox(int size) {}\n    public DefaultPkgBox(int size, String... tags) {}\n}\n",
    );
    let def_uri = "file:///workspace/DefaultCaller.java";
    let def_src = "public class DefaultCaller {\n    void f() {\n        var b = new DefaultPkgBox(1, \"a\");\n    }\n}\n";
    let _ = open_doc(&mut server, def_uri, def_src);

    let sig_def = request_signature(
        &mut server,
        110,
        def_uri,
        pos_in(def_src, "new DefaultPkgBox(1, \"a\")", "\"a\""),
    )
    .expect("default pkg ctor sig");
    assert_eq!(
        sig_def.get("activeParameter").and_then(Value::as_u64),
        Some(1)
    );
    assert!(
        signature_labels(&sig_def)
            .iter()
            .any(|l| l.contains("java.lang.String... tags"))
    );

    let _ = open_doc(
        &mut server,
        "file:///workspace/demo/SamePkgCtor.java",
        "package demo;\npublic class SamePkgCtor {\n    public SamePkgCtor(int a, String b) {}\n    public SamePkgCtor(int a, String... rest) {}\n}\n",
    );
    let uri = "file:///workspace/demo/CtorSigs.java";
    let src = r#"package demo;

import java.util.ArrayList;
import java.util.Map;

public class CtorSigs {
    void build() {
        var sb = new StringBuilder("hi");
        var list = new ArrayList<Map<String, Integer>>(16);
        var same = new SamePkgCtor(1, "two");
        var unknown = new NoSuchCtor(1);
    }
}
"#;
    let _ = open_doc(&mut server, uri, src);

    let sig_sb = request_signature(
        &mut server,
        111,
        uri,
        pos_in(src, "new StringBuilder(\"hi\")", "\"hi\""),
    )
    .expect("StringBuilder sig");
    assert!(!signature_labels(&sig_sb).is_empty());

    let sig_al = request_signature(
        &mut server,
        112,
        uri,
        pos_in(src, "new ArrayList<Map<String, Integer>>(16)", "16"),
    )
    .expect("ArrayList sig");
    assert!(!signature_labels(&sig_al).is_empty());

    let sig_same = request_signature(
        &mut server,
        113,
        uri,
        pos_in(src, "new SamePkgCtor(1, \"two\")", "\"two\""),
    )
    .expect("SamePkgCtor sig");
    assert_eq!(
        sig_same.get("activeParameter").and_then(Value::as_u64),
        Some(1)
    );

    assert!(
        request_signature(&mut server, 114, uri, pos_in(src, "new NoSuchCtor(1)", "1")).is_none()
    );
}

const METHOD_SIGS_SRC: &str = r#"package demo;

class GenBase<T> {
    void put(T item) {}
}

class GenSub extends GenBase<String> {
    @Override
    void put(String item) {}
    void callPut() {
        put("val");
    }
}

public class MethodSigs {
    int calc(int x) { return x; }
    int calc(int x, String label, double... extras) { return x; }

    void calls() {
        MixedStatic.mixed(1);
        String s = "abc";
        s.compareTo("def");
        int prim = 5;
        prim.bogus(1);
        calc(1, "lbl", 2.0);
        noSuchMethod(1, 2);
        int parens = (1 + 2);
        boolean gt = prim > (1 + 2);
    }
}
"#;

#[test]
fn test_signature_help_methods_overloads_and_edge_cases() {
    let Some(mut server) = make_server() else {
        return;
    };

    let _ = open_doc(
        &mut server,
        "file:///workspace/demo/MixedStatic.java",
        "package demo;\npublic class MixedStatic {\n    public static void mixed(int x) {}\n    public void mixed(int x, int y) {}\n}\n",
    );
    let uri = "file:///workspace/demo/MethodSigs.java";
    let src = METHOD_SIGS_SRC;
    let _ = open_doc(&mut server, uri, src);

    let sig_static = request_signature(
        &mut server,
        115,
        uri,
        pos_in(src, "MixedStatic.mixed(1)", "1"),
    )
    .expect("static mixed sig");
    assert_eq!(signature_labels(&sig_static).len(), 1);

    let sig_cmp = request_signature(
        &mut server,
        116,
        uri,
        pos_in(src, "s.compareTo(\"def\")", "\"def\""),
    )
    .expect("compareTo sig");
    assert!(!signature_labels(&sig_cmp).is_empty());

    let sig_calc = request_signature(
        &mut server,
        118,
        uri,
        pos_in(src, "calc(1, \"lbl\", 2.0)", "2.0"),
    )
    .expect("calc sig");
    assert_eq!(
        sig_calc.get("activeParameter").and_then(Value::as_u64),
        Some(2)
    );
    assert!(
        signature_labels(&sig_calc)
            .iter()
            .any(|l| l.contains("double...")),
        "labels={:?}",
        signature_labels(&sig_calc)
    );

    let sig_put = request_signature(
        &mut server,
        119,
        uri,
        pos_in(src, "put(\"val\")", "\"val\""),
    )
    .expect("put sig");
    assert!(!signature_labels(&sig_put).is_empty());

    let none_positions = [
        pos_in(src, "prim.bogus(1)", "1"),
        pos_in(src, "noSuchMethod(1, 2)", "1"),
        pos_in(src, "int parens = (1 + 2);", "1"),
        pos_in(src, "boolean gt = prim > (1 + 2);", "1"),
        pos_of(src, "int prim = 5;"),
    ];
    for (idx, pos) in none_positions.into_iter().enumerate() {
        let id = i64::try_from(idx + 120).expect("id");
        assert!(request_signature(&mut server, id, uri, pos).is_none());
    }
}

#[test]
fn test_signature_help_scanner_comments_literals_and_nesting() {
    let Some(mut server) = make_server() else {
        return;
    };

    let scan_uri = "file:///workspace/demo/SigScan.java";
    let scan_src = r#"package demo;

public class SigScan {
    void multi(String a, String b, char c, int d, int[] e, int f) {}
    int inner(int x, int y) { return x + y; }

    void scanAll(int[] nums) {
        char comma = ',';
        // line comment with ( and ,
        /* block comment with ( and , and * star */
        multi(
            """
            text block \" with ( and , inside
            """,
            "string \" with ( and , inside",
            '\'',
            inner(1, 2),
            new int[]{1, 2, nums[0]},
            99
        );
    }
}
"#;
    let _ = open_doc(&mut server, scan_uri, scan_src);

    let sig_outer = request_signature(&mut server, 130, scan_uri, pos_of(scan_src, "99"))
        .expect("outer multi sig");
    assert_eq!(
        sig_outer.get("activeParameter").and_then(Value::as_u64),
        Some(5)
    );
    assert!(
        signature_labels(&sig_outer)
            .iter()
            .any(|l| l.contains("void multi("))
    );

    let sig_inner = request_signature(
        &mut server,
        131,
        scan_uri,
        pos_in(scan_src, "inner(1, 2)", "2"),
    )
    .expect("inner sig");
    assert_eq!(
        sig_inner.get("activeParameter").and_then(Value::as_u64),
        Some(1)
    );
    assert!(
        signature_labels(&sig_inner)
            .iter()
            .any(|l| l.contains("int inner(int, int)")),
        "labels={:?}",
        signature_labels(&sig_inner)
    );
}
