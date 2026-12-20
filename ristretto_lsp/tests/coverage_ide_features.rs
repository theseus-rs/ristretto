//! Comprehensive integration tests targeting high line coverage across `ristretto_lsp` IDE
//! feature providers: hierarchy, code actions, folding, rename, inlay hints, code lens,
//! navigation, symbols, semantic tokens, and diagnostics.

#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::assert_is_empty,
    clippy::expect_used,
    clippy::too_many_lines,
    reason = "integration tests assert protocol responses and cover all branches per feature"
)]

use lsp_types::{
    CodeActionKind, DiagnosticSeverity, DiagnosticTag, DocumentHighlightKind,
    DocumentSymbolResponse, FoldingRangeKind, InlayHintKind, Position, Range, SemanticTokensResult,
    SymbolKind, Uri,
};
use ristretto_compiler::{
    ClassPathIndex, CompilerOptions, FileId, LintOptions, SourceVersion, TargetVersion,
};
use ristretto_lsp::features::{
    code_action, code_lens, diagnostics, folding, inlay_hints, navigation, rename, semantic,
    symbols,
};
use ristretto_lsp::{
    DocumentStore, LspConfig, LspServer, OutgoingMessage, PositionEncoding, RpcResponse,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, OnceLock};

fn shared_classpath() -> Option<Arc<ClassPathIndex>> {
    static CP: OnceLock<Option<Arc<ClassPathIndex>>> = OnceLock::new();
    CP.get_or_init(|| {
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
        Some(cp)
    })
    .clone()
}

fn make_server_with_options(mut opts: CompilerOptions) -> Option<LspServer> {
    let cp = shared_classpath()?;
    opts.java_home = cp.java_home().map(Path::to_path_buf);
    let mut server = LspServer::with_classpath(opts, cp, LspConfig::default());
    let resp = send_request(&mut server, 1, "initialize", &json!({ "capabilities": {} }));
    assert!(resp.error.is_none(), "initialize error: {resp:?}");
    let _ = send_notification(&mut server, "initialized", &json!({}));
    Some(server)
}

fn make_server() -> Option<LspServer> {
    make_server_with_options(CompilerOptions {
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    })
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
        .find_map(|msg| match msg {
            OutgoingMessage::Response(resp) => Some(resp),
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

fn byte_offset_nth(text: &str, needle: &str, nth: usize) -> usize {
    let mut search_start = 0usize;
    let mut found = None;
    for _ in 0..=nth {
        let rest = text.get(search_start..).expect("valid search offset");
        let rel = rest.find(needle).expect("needle present in Java fixture");
        let abs = search_start + rel;
        found = Some(abs);
        search_start = abs + 1;
    }
    found.expect("found occurrence")
}

fn pos_of_nth(text: &str, needle: &str, nth: usize, byte_delta: usize) -> Value {
    let byte_idx = byte_offset_nth(text, needle, nth) + byte_delta;
    let prefix = text.get(..byte_idx).expect("valid byte_idx");
    let line = prefix.bytes().filter(|&b| b == b'\n').count();
    let line_start = prefix.rfind('\n').map_or(0, |idx| idx + 1);
    let col = text
        .get(line_start..byte_idx)
        .expect("valid line slice")
        .encode_utf16()
        .count();
    json!({ "line": line, "character": col })
}

fn pos_of(text: &str, needle: &str) -> Value {
    pos_of_nth(text, needle, 0, 0)
}

fn range_of(text: &str, needle: &str) -> Value {
    let start = pos_of_nth(text, needle, 0, 0);
    let end = pos_of_nth(text, needle, 0, needle.len());
    json!({ "start": start, "end": end })
}

fn full_range(text: &str) -> Value {
    let lines = text.bytes().filter(|&b| b == b'\n').count();
    json!({
        "start": { "line": 0, "character": 0 },
        "end": { "line": lines + 1, "character": 0 },
    })
}

fn result_array(resp: &RpcResponse) -> &[Value] {
    resp.result
        .as_ref()
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .expect("expected JSON array result")
}

fn names_of(items: &[Value], field: &str) -> BTreeSet<String> {
    items
        .iter()
        .filter_map(|item| item.get(field).and_then(Value::as_str).map(String::from))
        .collect()
}

fn dummy_hierarchy_item(uri: &str, data: &Value) -> Value {
    json!({
        "name": "Dummy",
        "kind": SymbolKind::METHOD,
        "uri": uri,
        "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 1 } },
        "selectionRange": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 1 } },
        "data": data,
    })
}

#[test]
fn test_type_hierarchy_full_coverage() {
    let Some(mut server) = make_server() else {
        return;
    };

    let pet_uri = "file:///ws/hier/Pet.java";
    let pet_src = "package hier;\npublic interface Pet { String speak(); }\n";
    let indoor_uri = "file:///ws/hier/IndoorPet.java";
    let indoor_src = "package hier;\npublic interface IndoorPet extends Pet { }\n";
    let animal_uri = "file:///ws/hier/Animal.java";
    let animal_src =
        "package hier;\npublic abstract class Animal { public abstract String kind(); }\n";
    let dog_uri = "file:///ws/hier/Dog.java";
    let dog_src = r#"package hier;
public class Dog extends Animal implements Pet, Runnable {
    @Override public String kind() { return "dog"; }
    @Override public String speak() { return "woof"; }
    @Override public void run() { }
}
"#;
    let enum_uri = "file:///ws/hier/PetEnum.java";
    let enum_src = r#"package hier;
public enum PetEnum implements Pet {
    CAT;
    @Override public String speak() { return "meow"; }
}
"#;
    let record_uri = "file:///ws/hier/PetRecord.java";
    let record_src = "package hier;\npublic record PetRecord(String label) implements Pet {\n    @Override public String speak() { return label; }\n}\n";
    let tag_uri = "file:///ws/hier/Tag.java";
    let tag_src = "package hier;\npublic @interface Tag { }\n";
    let nopkg_uri = "file:///ws/NoPkg.java";
    let nopkg_src = "class NoPkg { }\n";
    let runner_uri = "file:///ws/hier/Runner.java";
    let runner_src = r#"package hier;
public class Runner {
    void go() {
        Dog d = new Dog();
        d.speak();
        int n = 42;
        String s = "hi";
    }
}
"#;
    let compact_uri = "file:///ws/CompactHier.java";
    let compact_src = "void main() {\n    var self = this;\n    IO.println(self);\n}\n";

    for (uri, src) in [
        (pet_uri, pet_src),
        (indoor_uri, indoor_src),
        (animal_uri, animal_src),
        (dog_uri, dog_src),
        (enum_uri, enum_src),
        (record_uri, record_src),
        (tag_uri, tag_src),
        (nopkg_uri, nopkg_src),
        (runner_uri, runner_src),
        (compact_uri, compact_src),
    ] {
        let _ = open_doc(&mut server, uri, src);
    }

    // Prepare on Dog class -> supertypes include workspace superclass + interface, skip JDK Runnable.
    let dog_prep = send_request(
        &mut server,
        10,
        "textDocument/prepareTypeHierarchy",
        &json!({ "textDocument": { "uri": dog_uri }, "position": pos_of(dog_src, "Dog extends") }),
    );
    let dog_item = result_array(&dog_prep).first().cloned().expect("Dog item");
    assert_eq!(dog_item.get("name").and_then(Value::as_str), Some("Dog"));
    assert_eq!(dog_item.get("kind"), Some(&json!(SymbolKind::CLASS)));
    assert_eq!(dog_item.get("detail").and_then(Value::as_str), Some("hier"));

    let dog_supers = send_request(
        &mut server,
        11,
        "typeHierarchy/supertypes",
        &json!({ "item": dog_item }),
    );
    let super_names = names_of(result_array(&dog_supers), "name");
    assert!(super_names.contains("Animal"), "supers={super_names:?}");
    assert!(super_names.contains("Pet"), "supers={super_names:?}");
    assert!(!super_names.contains("Runnable"), "supers={super_names:?}");

    // Prepare on Pet interface -> subtypes across interface, class, enum, record.
    let pet_prep = send_request(
        &mut server,
        12,
        "textDocument/prepareTypeHierarchy",
        &json!({ "textDocument": { "uri": pet_uri }, "position": pos_of(pet_src, "Pet {") }),
    );
    let pet_item = result_array(&pet_prep).first().cloned().expect("Pet item");
    let pet_subs = send_request(
        &mut server,
        13,
        "typeHierarchy/subtypes",
        &json!({ "item": pet_item }),
    );
    let pet_sub_arr = result_array(&pet_subs);
    let pet_sub_names = names_of(pet_sub_arr, "name");
    for expected in ["IndoorPet", "Dog", "PetEnum", "PetRecord"] {
        assert!(pet_sub_names.contains(expected), "subs={pet_sub_names:?}");
    }
    assert!(pet_sub_arr.iter().any(
        |it| it.get("name").and_then(Value::as_str) == Some("PetEnum")
            && it.get("kind") == Some(&json!(SymbolKind::ENUM))
    ));

    // Subtypes on superclass Animal -> Dog.
    let animal_prep = send_request(
        &mut server,
        14,
        "textDocument/prepareTypeHierarchy",
        &json!({ "textDocument": { "uri": animal_uri }, "position": pos_of(animal_src, "Animal {") }),
    );
    let animal_item = result_array(&animal_prep).first().cloned().expect("Animal");
    let animal_subs = send_request(
        &mut server,
        15,
        "typeHierarchy/subtypes",
        &json!({ "item": animal_item }),
    );
    assert!(names_of(result_array(&animal_subs), "name").contains("Dog"));

    // Prepare on annotation, default-package class, and expression fallback (`d` in `d.speak()`).
    let tag_prep = send_request(
        &mut server,
        16,
        "textDocument/prepareTypeHierarchy",
        &json!({ "textDocument": { "uri": tag_uri }, "position": pos_of(tag_src, "Tag") }),
    );
    assert_eq!(
        result_array(&tag_prep).first().and_then(|v| v.get("kind")),
        Some(&json!(SymbolKind::INTERFACE))
    );
    let nopkg_prep = send_request(
        &mut server,
        17,
        "textDocument/prepareTypeHierarchy",
        &json!({ "textDocument": { "uri": nopkg_uri }, "position": pos_of(nopkg_src, "NoPkg") }),
    );
    assert!(
        result_array(&nopkg_prep)
            .first()
            .is_some_and(|v| v.get("detail").is_none_or(Value::is_null))
    );
    let expr_prep = send_request(
        &mut server,
        18,
        "textDocument/prepareTypeHierarchy",
        &json!({ "textDocument": { "uri": runner_uri }, "position": pos_of(runner_src, "d.speak") }),
    );
    assert_eq!(
        result_array(&expr_prep)
            .first()
            .and_then(|v| v.get("name"))
            .and_then(Value::as_str),
        Some("Dog")
    );

    // Non-source / primitive / compact-source `this` prepare returns null.
    for (req_id, uri, pos) in [
        (19, runner_uri, pos_of(runner_src, "42")),
        (20, runner_uri, pos_of(runner_src, "\"hi\"")),
        (21, compact_uri, pos_of(compact_src, "this")),
    ] {
        let resp = send_request(
            &mut server,
            req_id,
            "textDocument/prepareTypeHierarchy",
            &json!({ "textDocument": { "uri": uri }, "position": pos }),
        );
        assert_eq!(resp.result, Some(Value::Null), "req_id={req_id}");
    }

    // Invalid / unknown data in supertypes and subtypes returns empty array.
    let bad_super_null = send_request(
        &mut server,
        22,
        "typeHierarchy/supertypes",
        &json!({ "item": dummy_hierarchy_item(dog_uri, &Value::Null) }),
    );
    assert!(result_array(&bad_super_null).is_empty());
    let bad_super_unknown = send_request(
        &mut server,
        23,
        "typeHierarchy/supertypes",
        &json!({ "item": dummy_hierarchy_item(dog_uri, &json!({ "internal_name": "no/Such" })) }),
    );
    assert!(result_array(&bad_super_unknown).is_empty());
    let bad_sub_null = send_request(
        &mut server,
        24,
        "typeHierarchy/subtypes",
        &json!({ "item": dummy_hierarchy_item(dog_uri, &Value::Null) }),
    );
    assert!(result_array(&bad_sub_null).is_empty());
}

#[test]
fn test_call_hierarchy_incoming_and_outgoing() {
    let Some(mut server) = make_server() else {
        return;
    };

    let worker_uri = "file:///ws/call/Worker.java";
    let worker_src = "package call;

public class Worker {
    private int base;

    public Worker(int base) {
        this.base = base;
        helper(base);
    }

    public int helper(int x) {
        if (x <= 0) {
            return 0;
        }
        System.out.println(x);
        return helper(x - 1) + leaf();
    }

    public int leaf() {
        return base;
    }
}
";
    let multi_uri = "file:///ws/call/MultiDecl.java";
    let multi_src = "package call;

class UnrelatedFirst {
    void dummy() { }
}

public class MultiDecl {
    int fieldInit = new Worker(1).leaf();

    static {
        new Worker(2).leaf();
    }

    static class Nested {
        int runNested(Worker w) {
            return w.leaf();
        }
    }
}

interface CallIface {
    default int callFromIface(Worker w) {
        return w.leaf();
    }
}

enum CallEnum {
    ONE;
    int callFromEnum(Worker w) {
        return w.leaf();
    }
}

@interface CallAnno {
    class AnnoHelper {
        int callFromAnno(Worker w) {
            return w.leaf();
        }
    }
}

record CallRecord(int v) {
    CallRecord {
        new Worker(v).leaf();
    }
    int callFromRecord(Worker w) {
        return w.leaf();
    }
}
";
    let compact_uri = "file:///ws/CompactCaller.java";
    let compact_src = "import call.Worker;

void compactHelper(Worker w) {
    w.leaf();
}

void main() {
    var w = new Worker(3);
    compactHelper(w);
    w.helper(2);
    w.helper(1);
}
";
    let mod_uri = "file:///ws/module-info.java";
    let mod_src = "module call.demo { }\n";
    let broken_uri = "file:///ws/BrokenDecl.java";
    let broken_src =
        "package call;\n+\nclass AfterError {\n    int ok(Worker w) { return w.leaf(); }\n}\n";

    for (uri, src) in [
        (worker_uri, worker_src),
        (multi_uri, multi_src),
        (compact_uri, compact_src),
        (mod_uri, mod_src),
        (broken_uri, broken_src),
    ] {
        let _ = open_doc(&mut server, uri, src);
    }

    // Incoming calls to Worker.leaf from class, nested class, interface, enum, annotation helper,
    // record compact ctor, record method, compact source file, and ignoring field/static init.
    let leaf_prep = send_request(
        &mut server,
        10,
        "textDocument/prepareCallHierarchy",
        &json!({ "textDocument": { "uri": worker_uri }, "position": pos_of_nth(worker_src, "leaf()", 1, 0) }),
    );
    let leaf_item = result_array(&leaf_prep).first().cloned().expect("leaf");
    let leaf_in = send_request(
        &mut server,
        11,
        "callHierarchy/incomingCalls",
        &json!({ "item": leaf_item }),
    );
    let leaf_callers: BTreeSet<String> = result_array(&leaf_in)
        .iter()
        .filter_map(|c| {
            c.pointer("/from/name")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .collect();
    for caller in [
        "helper",
        "runNested",
        "callFromIface",
        "callFromEnum",
        "callFromAnno",
        "CallRecord",
        "callFromRecord",
        "compactHelper",
    ] {
        assert!(
            leaf_callers.contains(caller),
            "leaf_callers={leaf_callers:?}"
        );
    }

    // Prepare + incoming + outgoing on Worker constructor (`new Worker(...)` non-MethodCall path).
    let ctor_prep = send_request(
        &mut server,
        12,
        "textDocument/prepareCallHierarchy",
        &json!({ "textDocument": { "uri": worker_uri }, "position": pos_of(worker_src, "Worker(int") }),
    );
    let ctor_item = result_array(&ctor_prep).first().cloned().expect("ctor");
    assert_eq!(
        ctor_item.get("name").and_then(Value::as_str),
        Some("Worker")
    );
    assert_eq!(ctor_item.get("kind"), Some(&json!(SymbolKind::CONSTRUCTOR)));

    let ctor_in = send_request(
        &mut server,
        13,
        "callHierarchy/incomingCalls",
        &json!({ "item": ctor_item }),
    );
    assert!(!result_array(&ctor_in).is_empty(), "ctor_in={ctor_in:?}");

    let ctor_out = send_request(
        &mut server,
        14,
        "callHierarchy/outgoingCalls",
        &json!({ "item": ctor_item }),
    );
    let ctor_callees: BTreeSet<String> = result_array(&ctor_out)
        .iter()
        .filter_map(|c| {
            c.pointer("/to/name")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .collect();
    assert!(
        ctor_callees.contains("helper"),
        "ctor_callees={ctor_callees:?}"
    );

    // Outgoing calls from recursive Worker.helper (skips synthetic JDK println).
    let helper_prep = send_request(
        &mut server,
        15,
        "textDocument/prepareCallHierarchy",
        &json!({ "textDocument": { "uri": worker_uri }, "position": pos_of(worker_src, "helper(int") }),
    );
    let helper_item = result_array(&helper_prep).first().cloned().expect("helper");
    let helper_out = send_request(
        &mut server,
        16,
        "callHierarchy/outgoingCalls",
        &json!({ "item": helper_item }),
    );
    let helper_callees: BTreeSet<String> = result_array(&helper_out)
        .iter()
        .filter_map(|c| {
            c.pointer("/to/name")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .collect();
    assert!(
        helper_callees.contains("helper"),
        "helper_callees={helper_callees:?}"
    );
    assert!(
        helper_callees.contains("leaf"),
        "helper_callees={helper_callees:?}"
    );
    assert!(
        !helper_callees.contains("println"),
        "helper_callees={helper_callees:?}"
    );

    // Outgoing calls from CompactCaller.main (groups 2 calls to `helper` + non-MethodCall `new Worker`).
    let main_prep = send_request(
        &mut server,
        17,
        "textDocument/prepareCallHierarchy",
        &json!({ "textDocument": { "uri": compact_uri }, "position": pos_of(compact_src, "main()") }),
    );
    let main_item = result_array(&main_prep)
        .first()
        .cloned()
        .expect("compact main");
    let main_out = send_request(
        &mut server,
        18,
        "callHierarchy/outgoingCalls",
        &json!({ "item": main_item }),
    );
    let main_out_arr = result_array(&main_out);
    assert!(
        main_out_arr.iter().any(|c| {
            c.pointer("/to/name").and_then(Value::as_str) == Some("helper")
                && c.get("fromRanges")
                    .and_then(Value::as_array)
                    .is_some_and(|r| r.len() == 2)
        }),
        "main_out={main_out_arr:?}"
    );
    assert!(
        main_out_arr
            .iter()
            .any(|c| c.pointer("/to/name").and_then(Value::as_str) == Some("Worker")),
        "main_out={main_out_arr:?}"
    );
}

#[test]
fn test_call_hierarchy_edge_cases() {
    let Some(mut server) = make_server() else {
        return;
    };

    let worker_uri = "file:///ws/calledge/Worker.java";
    let worker_src = "package calledge;
public class Worker {
    int base = 1;
    public int leaf() {
        System.out.println(base);
        return base;
    }
}
";
    let multi_uri = "file:///ws/calledge/Decls.java";
    let multi_src = "package calledge;
interface I { default int f(Worker w) { return w.leaf(); } }
enum E { A; int f(Worker w) { return w.leaf(); } }
@interface A { class H { int f(Worker w) { return w.leaf(); } } }
record R(int x) {
    R { new Worker().leaf(); }
    int f(Worker w) { return w.leaf(); }
}
";
    let mod_uri = "file:///ws/calledge/module-info.java";
    let mod_src = "module calledge.mod { }\n";
    let broken_uri = "file:///ws/calledge/Broken.java";
    let broken_src = "package calledge;\n+\nclass Ok { }\n";

    for (uri, src) in [
        (worker_uri, worker_src),
        (multi_uri, multi_src),
        (mod_uri, mod_src),
        (broken_uri, broken_src),
    ] {
        let _ = open_doc(&mut server, uri, src);
    }

    // Outgoing calls from interface default method, enum method, annotation nested method, and record compact ctor.
    for (req_id, pos) in [
        (10, pos_of(multi_src, "f(Worker w) { return w.leaf(); } }")),
        (11, pos_of_nth(multi_src, "f(Worker w)", 1, 0)),
        (12, pos_of_nth(multi_src, "f(Worker w)", 2, 0)),
        (13, pos_of(multi_src, "R {")),
    ] {
        let prep = send_request(
            &mut server,
            req_id,
            "textDocument/prepareCallHierarchy",
            &json!({ "textDocument": { "uri": multi_uri }, "position": pos }),
        );
        let item = result_array(&prep).first().cloned().expect("prep item");
        let out = send_request(
            &mut server,
            req_id + 100,
            "callHierarchy/outgoingCalls",
            &json!({ "item": item }),
        );
        assert!(
            result_array(&out)
                .iter()
                .any(|c| c.pointer("/to/name").and_then(Value::as_str) == Some("leaf")),
            "req_id={req_id} out={out:?}"
        );
    }

    // Prepare on field / keyword / JDK `println` -> None.
    for (req_id, pos) in [
        (20, pos_of(worker_src, "base = 1")),
        (21, pos_of(worker_src, "package calledge")),
        (22, pos_of(worker_src, "println")),
    ] {
        let resp = send_request(
            &mut server,
            req_id,
            "textDocument/prepareCallHierarchy",
            &json!({ "textDocument": { "uri": worker_uri }, "position": pos }),
        );
        assert_eq!(resp.result, Some(Value::Null), "req_id={req_id}");
    }

    // Invalid data, missing file_path, modular file, and TypeDecl::Error offset in incoming/outgoing.
    let plus_off = u32::try_from(byte_offset_nth(broken_src, "+", 0)).expect("u32 offset");
    let bad_payloads = [
        (30, "callHierarchy/incomingCalls", Value::Null),
        (
            31,
            "callHierarchy/incomingCalls",
            json!({ "owner": "x", "method": "m", "descriptor": "()V", "file_path": "/ws/no/Ghost.java", "decl_start": 0, "decl_end": 1 }),
        ),
        (32, "callHierarchy/outgoingCalls", Value::Null),
        (
            33,
            "callHierarchy/outgoingCalls",
            json!({ "owner": "x", "method": "m", "descriptor": "()V", "file_path": "/ws/no/Ghost.java", "decl_start": 0, "decl_end": 1 }),
        ),
        (
            34,
            "callHierarchy/outgoingCalls",
            json!({ "owner": "x", "method": "m", "descriptor": "()V", "file_path": "/ws/calledge/module-info.java", "decl_start": 0, "decl_end": 1 }),
        ),
        (
            35,
            "callHierarchy/outgoingCalls",
            json!({ "owner": "x", "method": "m", "descriptor": "()V", "file_path": "/ws/calledge/Broken.java", "decl_start": plus_off, "decl_end": plus_off + 1 }),
        ),
    ];
    for (req_id, method, data) in bad_payloads {
        let resp = send_request(
            &mut server,
            req_id,
            method,
            &json!({ "item": dummy_hierarchy_item(worker_uri, &data) }),
        );
        assert!(
            result_array(&resp).is_empty(),
            "req_id={req_id} resp={resp:?}"
        );
    }
}

#[test]
fn test_code_actions_auto_import_and_quickfixes() {
    let Some(mut server) = make_server() else {
        return;
    };

    let widget_uri = "file:///ws/other/CustomWidget.java";
    let _ = open_doc(
        &mut server,
        widget_uri,
        "package other;\npublic class CustomWidget { }\n",
    );
    let same_uri = "file:///ws/app/SamePkgThing.java";
    let _ = open_doc(
        &mut server,
        same_uri,
        "package app;\npublic class SamePkgThing {\n    public static class InnerWidget { }\n}\n",
    );

    let needs_uri = "file:///ws/app/NeedsImports.java";
    let needs_src = r#"package app;

import java.util.List;

public class NeedsImports {
    HashMap a;
    HashMap b;
    BitSet bits;
    CustomWidget w;
    InnerWidget iw;
    SamePkgThing s;
    List<int> prim1;
    List<int> prim2;
    int mismatch = "nope";
    int missing = unknownLocal;
}
"#;
    let _ = open_doc(&mut server, needs_uri, needs_src);

    let nopkg_uri = "file:///ws/NoPkgAuto.java";
    let nopkg_src = "public class NoPkgAuto {\n    BigDecimal amount;\n}\n";
    let _ = open_doc(&mut server, nopkg_uri, nopkg_src);

    let abs_uri = "file:///ws/app/MissingAbstract.java";
    let abs_src = "package app;\ninterface Task { void execute(int count); }\npublic class MissingAbstract implements Task { }\n";
    let _ = open_doc(&mut server, abs_uri, abs_src);

    let semi_uri = "file:///ws/app/MissingSemi.java";
    let semi_src =
        "package app;\npublic class MissingSemi {\n    void f() {\n        int x = 1\n    }\n}\n";
    let _ = open_doc(&mut server, semi_uri, semi_src);

    // Full range on NeedsImports: auto-import JDK + workspace class, dedup duplicate suggestions,
    // and ignore non-type / lowercase diagnostics.
    let all_actions = send_request(
        &mut server,
        10,
        "textDocument/codeAction",
        &json!({
            "textDocument": { "uri": needs_uri },
            "range": full_range(needs_src),
            "context": { "diagnostics": [] },
        }),
    );
    let titles = names_of(result_array(&all_actions), "title");
    assert!(
        titles.contains("Import 'java.util.HashMap'"),
        "titles={titles:?}"
    );
    assert!(
        titles.contains("Import 'java.util.BitSet'"),
        "titles={titles:?}"
    );
    assert!(
        titles.contains("Import 'other.CustomWidget'"),
        "titles={titles:?}"
    );
    assert!(
        titles.iter().any(|t| t.contains("Integer")),
        "expected primitive-wrapper quickfix, got {titles:?}"
    );

    // Narrow range overlapping only `HashMap a;` skips diagnostics on other lines.
    let narrow = send_request(
        &mut server,
        11,
        "textDocument/codeAction",
        &json!({
            "textDocument": { "uri": needs_uri },
            "range": range_of(needs_src, "HashMap a;"),
            "context": { "diagnostics": [], "only": ["quickfix"] },
        }),
    );
    let narrow_titles = names_of(result_array(&narrow), "title");
    assert!(narrow_titles.contains("Import 'java.util.HashMap'"));
    assert!(!narrow_titles.contains("Organize imports"));

    // No-package file auto-import (`java.math.BigDecimal` is unambiguous -> preferred)
    // alongside the lazy generative `Create class` quick-fix (non-preferred).
    let nopkg_actions = send_request(
        &mut server,
        12,
        "textDocument/codeAction",
        &json!({
            "textDocument": { "uri": nopkg_uri },
            "range": range_of(nopkg_src, "BigDecimal"),
            "context": { "diagnostics": [] },
        }),
    );
    assert!(
        result_array(&nopkg_actions)
            .iter()
            .any(|a| a.get("title").and_then(Value::as_str)
                == Some("Import 'java.math.BigDecimal'")
                && a.get("kind") == Some(&json!(CodeActionKind::QUICKFIX))
                && a.get("isPreferred") == Some(&json!(true))
                && a.get("diagnostics")
                    .and_then(Value::as_array)
                    .is_some_and(|d| !d.is_empty())),
        "nopkg_actions={nopkg_actions:?}"
    );
    assert!(
        result_array(&nopkg_actions)
            .iter()
            .any(
                |a| a.get("title").and_then(Value::as_str) == Some("Create class `BigDecimal`")
                    && a.get("kind") == Some(&json!(CodeActionKind::QUICKFIX))
                    && a.get("isPreferred") == Some(&json!(false))
            ),
        "nopkg_actions={nopkg_actions:?}"
    );

    // Compiler quick-fixes for missing abstract method and missing semicolon, plus `only` filtering.
    let abs_actions = send_request(
        &mut server,
        13,
        "textDocument/codeAction",
        &json!({
            "textDocument": { "uri": abs_uri },
            "range": full_range(abs_src),
            "context": { "diagnostics": [] },
        }),
    );
    assert!(
        names_of(result_array(&abs_actions), "title")
            .iter()
            .any(|t| t.contains("execute")),
        "abs_actions={abs_actions:?}"
    );
    let semi_actions = send_request(
        &mut server,
        14,
        "textDocument/codeAction",
        &json!({
            "textDocument": { "uri": semi_uri },
            "range": full_range(semi_src),
            "context": { "diagnostics": [] },
        }),
    );
    assert!(
        names_of(result_array(&semi_actions), "title")
            .iter()
            .any(|t| t.contains(';')),
        "semi_actions={semi_actions:?}"
    );

    // Unmatched `only` kind filters everything out; direct invalid FileId returns empty.
    let refactor_only = send_request(
        &mut server,
        15,
        "textDocument/codeAction",
        &json!({
            "textDocument": { "uri": needs_uri },
            "range": full_range(needs_src),
            "context": { "diagnostics": [], "only": ["refactor"] },
        }),
    );
    assert!(result_array(&refactor_only).is_empty());

    let analysis = server.workspace().analysis();
    let uri = Uri::from_str(needs_uri).expect("uri");
    assert!(
        code_action::code_actions(
            &analysis,
            &DocumentStore::new(),
            FileId(9999),
            &uri,
            Range::default(),
            None,
            PositionEncoding::Utf16,
        )
        .is_empty()
    );
}

#[test]
fn test_code_actions_organize_imports() {
    let Some(mut server) = make_server() else {
        return;
    };

    let no_imp_uri = "file:///ws/org/NoImports.java";
    let _ = open_doc(
        &mut server,
        no_imp_uri,
        "package org;\npublic class NoImports { }\n",
    );

    let clean_uri = "file:///ws/org/AlreadyClean.java";
    let clean_src = "package org;\n\nimport java.util.List;\n\npublic class AlreadyClean {\n    List<String> xs;\n}\n";
    let _ = open_doc(&mut server, clean_uri, clean_src);

    let messy_uri = "file:///ws/org/MessyImports.java";
    let messy_src = "package org;

import java.util.Set;
import java.util.List;
import java.lang.String;
import java.io.*;
import static java.lang.Math.min;
import static java.lang.Math.max;
import static java.util.Collections.*;
import module java.base;

public class MessyImports {
    List<String> list;
    int m = max(1, 2);
}
";
    let _ = open_doc(&mut server, messy_uri, messy_src);

    // No imports -> no organize action.
    let no_imp = send_request(
        &mut server,
        10,
        "textDocument/codeAction",
        &json!({
            "textDocument": { "uri": no_imp_uri },
            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 1, "character": 0 } },
            "context": { "diagnostics": [], "only": ["source.organizeImports"] },
        }),
    );
    assert!(result_array(&no_imp).is_empty());

    // Already clean imports -> replacement == original -> no action.
    let clean = send_request(
        &mut server,
        11,
        "textDocument/codeAction",
        &json!({
            "textDocument": { "uri": clean_uri },
            "range": full_range(clean_src),
            "context": { "diagnostics": [], "only": ["source"] },
        }),
    );
    assert!(result_array(&clean).is_empty());

    // All 5 import kinds: module, static single (used/unused), static on-demand, type on-demand,
    // single type (used/unused/implicit java.lang).
    let messy = send_request(
        &mut server,
        12,
        "textDocument/codeAction",
        &json!({
            "textDocument": { "uri": messy_uri },
            "range": full_range(messy_src),
            "context": { "diagnostics": [], "only": ["source"] },
        }),
    );
    let org_action = result_array(&messy)
        .iter()
        .find(|a| a.get("kind") == Some(&json!(CodeActionKind::SOURCE_ORGANIZE_IMPORTS)))
        .expect("Organize imports action");
    let pointer = format!("/edit/changes/{}/0/newText", messy_uri.replace('/', "~1"));
    let new_text = org_action
        .pointer(&pointer)
        .and_then(Value::as_str)
        .expect("organize imports text");
    assert!(
        new_text.contains("import module java.base;"),
        "new_text={new_text}"
    );
    assert!(
        new_text.contains("import static java.lang.Math.max;"),
        "new_text={new_text}"
    );
    assert!(
        new_text.contains("import static java.util.Collections.*;"),
        "new_text={new_text}"
    );
    assert!(
        new_text.contains("import java.io.*;"),
        "new_text={new_text}"
    );
    assert!(
        new_text.contains("import java.util.List;"),
        "new_text={new_text}"
    );
    assert!(!new_text.contains("java.util.Set"), "new_text={new_text}");
    assert!(
        !new_text.contains("java.lang.String"),
        "new_text={new_text}"
    );
    assert!(!new_text.contains("Math.min"), "new_text={new_text}");
}

#[test]
fn test_folding_ranges_full_coverage() {
    let Some(mut server) = make_server() else {
        return;
    };

    let fold_uri = "file:///ws/FoldFull.java";
    let fold_src = r#"import java.util.List;
import java.util.Map;
import java.util.Set;

/**
 * Multi-line Javadoc comment.
 * Second line.
 */
/*
 * Multi-line block comment.
 */
/* single-line block comment */
// single-line comment
public class FoldFull { void sameLineMethod() {
    int[] nums = {
        1,
        2,
        3
    };
    if (nums.length > 0) {
        switch (nums[0]) {
            case 1 -> {
                String tb = """
                        hello
                        world
                        """;
                System.out.println(tb);
            }
            default -> { }
        }
    }
}
void twoLine() {
}
void empty() { }
}
"#;
    let edge_uri = "file:///ws/FoldEdge.java";
    let edge_src = "import java.util.List; import java.util.Map;\npublic class FoldEdge {\n    List<String> a;\n    Map<String, String> b;\n}}\n";

    let _ = open_doc(&mut server, fold_uri, fold_src);
    let _ = open_doc(&mut server, edge_uri, edge_src);

    let resp = send_request(
        &mut server,
        10,
        "textDocument/foldingRange",
        &json!({ "textDocument": { "uri": fold_uri } }),
    );
    let folds = result_array(&resp);

    assert!(
        folds
            .iter()
            .any(|f| f.get("kind") == Some(&json!(FoldingRangeKind::Imports))
                && f.get("collapsedText").and_then(Value::as_str) == Some("import ...")),
        "expected imports fold: {folds:?}"
    );
    let comment_folds = folds
        .iter()
        .filter(|f| f.get("kind") == Some(&json!(FoldingRangeKind::Comment)))
        .count();
    assert_eq!(
        comment_folds, 2,
        "expected Javadoc + block comment folds: {folds:?}"
    );
    assert!(
        folds
            .iter()
            .any(|f| f.get("kind") == Some(&json!(FoldingRangeKind::Region))
                && f.get("collapsedText").and_then(Value::as_str) == Some("\"\"\"...\"\"\"")),
        "expected text-block fold: {folds:?}"
    );

    // Two braces open on the same line (`public class FoldFull { void sameLineMethod() {`):
    // verify descending endLine tie-break ordering.
    let same_line = pos_of(fold_src, "public class FoldFull")
        .get("line")
        .and_then(Value::as_u64)
        .expect("line");
    let same_line_ends: Vec<u64> = folds
        .iter()
        .filter(|f| f.get("startLine").and_then(Value::as_u64) == Some(same_line))
        .filter_map(|f| f.get("endLine").and_then(Value::as_u64))
        .collect();
    assert_eq!(same_line_ends.len(), 2, "same_line_ends={same_line_ends:?}");
    assert!(same_line_ends.first() > same_line_ends.get(1));

    // Same-line imports produce no import fold and extra `}` does not panic.
    let edge_resp = send_request(
        &mut server,
        11,
        "textDocument/foldingRange",
        &json!({ "textDocument": { "uri": edge_uri } }),
    );
    assert!(
        !result_array(&edge_resp)
            .iter()
            .any(|f| f.get("kind") == Some(&json!(FoldingRangeKind::Imports)))
    );

    let analysis = server.workspace().analysis();
    assert!(folding::folding_ranges(&analysis, FileId(9999)).is_empty());
}

#[test]
fn test_rename_full_coverage() {
    let Some(mut server) = make_server() else {
        return;
    };

    let base_uri = "file:///ws/ren/Base.java";
    let base_src = "package ren;

public class Base {
    public int count;

    public Base(int initial) {
        this.count = initial;
    }

    public int compute(int delta) {
        int local = this.count + delta;
        return local + local;
    }
}
";
    let sub_uri = "file:///ws/ren/Sub.java";
    let sub_src = "package ren;

public class Sub extends Base {
    public Sub() {
        super(10);
    }

    public int useIt() {
        Base b = new Base(5);
        int c = b.count + b.count;
        var _ = b.compute(1);
        return c + b.compute(2);
    }
}
";
    let shade_uri = "file:///ws/ren/Shade.java";
    let shade_src = "package ren;

public enum Shade {
    RED, BLUE;

    public static Shade[] all() {
        return Shade.values();
    }
}
";
    let point_uri = "file:///ws/ren/Point.java";
    let point_src = "package ren;

public record Point(int x) {
    public static String describe(Point p) {
        return p.toString();
    }
}
";

    for (uri, src) in [
        (base_uri, base_src),
        (sub_uri, sub_src),
        (shade_uri, shade_src),
        (point_uri, point_src),
    ] {
        let _ = open_doc(&mut server, uri, src);
    }

    // 1. Local variable rename with 2 references on the same line (`local + local`).
    let local_ren = send_request(
        &mut server,
        10,
        "textDocument/rename",
        &json!({
            "textDocument": { "uri": base_uri },
            "position": pos_of(base_src, "local ="),
            "newName": "sum",
        }),
    );
    let local_edits = local_ren
        .result
        .as_ref()
        .and_then(|r| r.pointer(&format!("/changes/{}", base_uri.replace('/', "~1"))))
        .and_then(Value::as_array)
        .expect("local edits");
    assert_eq!(local_edits.len(), 3, "local_edits={local_edits:?}");

    // 2. Field rename across files (`this.count`, `b.count + b.count` -> FieldAccess narrowing).
    let field_ren = send_request(
        &mut server,
        11,
        "textDocument/rename",
        &json!({
            "textDocument": { "uri": base_uri },
            "position": pos_of(base_src, "count;"),
            "newName": "total",
        }),
    );
    let field_changes = field_ren
        .result
        .as_ref()
        .and_then(|r| r.get("changes"))
        .and_then(Value::as_object)
        .expect("field changes");
    assert!(field_changes.contains_key(base_uri));
    assert_eq!(
        field_changes
            .get(sub_uri)
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(2),
        "field_changes={field_changes:?}"
    );

    // 3. Constructor rename (`new Base(5)` exercises `_ => {}` + token fallback).
    let ctor_ren = send_request(
        &mut server,
        12,
        "textDocument/rename",
        &json!({
            "textDocument": { "uri": base_uri },
            "position": pos_of(base_src, "Base(int"),
            "newName": "RenamedBase",
        }),
    );
    let ctor_changes = ctor_ren
        .result
        .as_ref()
        .and_then(|r| r.get("changes"))
        .and_then(Value::as_object)
        .expect("ctor changes");
    assert!(ctor_changes.contains_key(base_uri));
    assert!(ctor_changes.contains_key(sub_uri));

    // 4. Enum rename with `Shade.values()` (token fallback + `seen` dedup) and record rename
    //    with `p.toString()` (token fallback returning None -> skipped).
    let shade_ren = send_request(
        &mut server,
        13,
        "textDocument/rename",
        &json!({
            "textDocument": { "uri": shade_uri },
            "position": pos_of(shade_src, "Shade {"),
            "newName": "Tone",
        }),
    );
    assert!(
        shade_ren
            .result
            .as_ref()
            .is_some_and(|r| r.get("changes").is_some())
    );

    let point_ren = send_request(
        &mut server,
        14,
        "textDocument/rename",
        &json!({
            "textDocument": { "uri": point_uri },
            "position": pos_of(point_src, "Point(int"),
            "newName": "Coord",
        }),
    );
    let point_edits = point_ren
        .result
        .as_ref()
        .and_then(|r| r.pointer(&format!("/changes/{}", point_uri.replace('/', "~1"))))
        .and_then(Value::as_array)
        .expect("point edits");
    assert_eq!(
        point_edits.len(),
        2,
        "p.toString() must be skipped: {point_edits:?}"
    );

    // 5. Rejections: `_` unnamed variable (prepareRename & rename), invalid new names, JDK symbols.
    let prep_underscore = send_request(
        &mut server,
        15,
        "textDocument/prepareRename",
        &json!({ "textDocument": { "uri": sub_uri }, "position": pos_of(sub_src, "_ =") }),
    );
    assert_eq!(prep_underscore.result, Some(Value::Null));
    let ren_underscore = send_request(
        &mut server,
        16,
        "textDocument/rename",
        &json!({
            "textDocument": { "uri": sub_uri },
            "position": pos_of(sub_src, "_ ="),
            "newName": "named",
        }),
    );
    assert_eq!(ren_underscore.result, Some(Value::Null));

    for (req_id, bad) in [
        (20, ""),
        (21, "9bad"),
        (22, "bad-id"),
        (23, "class"),
        (24, "_"),
    ] {
        let resp = send_request(
            &mut server,
            req_id,
            "textDocument/rename",
            &json!({
                "textDocument": { "uri": base_uri },
                "position": pos_of(base_src, "local ="),
                "newName": bad,
            }),
        );
        assert_eq!(resp.result, Some(Value::Null), "bad={bad:?}");
    }

    let prep_jdk = send_request(
        &mut server,
        30,
        "textDocument/prepareRename",
        &json!({ "textDocument": { "uri": point_uri }, "position": pos_of(point_src, "String") }),
    );
    assert_eq!(prep_jdk.result, Some(Value::Null));

    assert!(rename::is_valid_java_identifier("validName"));
    assert!(rename::is_valid_java_identifier("_ok$1"));
    assert!(!rename::is_valid_java_identifier(""));
    assert!(!rename::is_valid_java_identifier("0nope"));
    assert!(!rename::is_valid_java_identifier("no-dash"));
    assert!(!rename::is_valid_java_identifier("return"));
    assert!(!rename::is_valid_java_identifier("_"));
}

#[test]
fn test_inlay_hints_full_coverage() {
    let Some(mut server) = make_server() else {
        return;
    };

    let hint_uri = "file:///ws/hints/HintDemo.java";
    let hint_src = r#"package hints;

import java.lang.invoke.MethodHandle;
import java.util.List;

public class HintDemo {
    void send(String message, int count) { }
    void log(String label, int... values) { }
    void weird(int arg0, String title) { }

    void run(MethodHandle mh) throws Throwable {
        var greeting = "hello";
        var _ = greeting.length();
        var bad = doesNotExist;
        int explicit = 1;
        for (var item : List.of("a", "b")) {
            System.out.println(item);
        }
        for (var _ : List.of(1, 2)) {
        }
        for (String s : List.of("x")) {
            System.out.println(s);
        }
        String message = "hi";
        String other = "yo";
        send(message, 42);
        send(other, 7);
        send("lit", 9);
        log("nums", 1, 2, 3);
        weird(5, "doc");
        this.noSuchMethod(1, 2);
        Object r1 = mh.invoke(1);
        Object r2 = mh.invoke(1, 2);
        System.out.println(explicit + "" + r1 + r2);
    }
}
"#;
    let _ = open_doc(&mut server, hint_uri, hint_src);

    let all_resp = send_request(
        &mut server,
        10,
        "textDocument/inlayHint",
        &json!({ "textDocument": { "uri": hint_uri }, "range": full_range(hint_src) }),
    );
    let hints = result_array(&all_resp);
    let labels = names_of(hints, "label");

    // Inferred `var` type hints (local + enhanced-for), skipping `_` and error types.
    assert!(labels.contains(": String"), "labels={labels:?}");
    let type_hint_count = hints
        .iter()
        .filter(|h| h.get("kind") == Some(&json!(InlayHintKind::TYPE)))
        .count();
    assert_eq!(
        type_hint_count, 2,
        "expected greeting + item type hints: {hints:?}"
    );

    // Parameter hints: `message:` skipped when arg ident matches `message`, `arg0` skipped,
    // varargs extra args break cleanly, same-line hints sorted by character.
    assert!(labels.contains("message:"), "labels={labels:?}");
    assert!(labels.contains("count:"), "labels={labels:?}");
    assert!(labels.contains("label:"), "labels={labels:?}");
    assert!(labels.contains("values:"), "labels={labels:?}");
    assert!(labels.contains("title:"), "labels={labels:?}");
    assert!(!labels.contains("arg0:"), "labels={labels:?}");

    let same_line_resp = send_request(
        &mut server,
        11,
        "textDocument/inlayHint",
        &json!({
            "textDocument": { "uri": hint_uri },
            "range": range_of(hint_src, "send(\"lit\", 9);"),
        }),
    );
    let same_line_hints = result_array(&same_line_resp);
    let same_line_labels: Vec<&str> = same_line_hints
        .iter()
        .filter_map(|h| h.get("label").and_then(Value::as_str))
        .collect();
    assert_eq!(same_line_labels, ["message:", "count:"]);
    assert!(
        same_line_hints
            .iter()
            .all(|h| h.get("kind") == Some(&json!(InlayHintKind::PARAMETER)))
    );

    // Trivial-name skip on `send(message, 42);` emits only `count:`.
    let skip_resp = send_request(
        &mut server,
        12,
        "textDocument/inlayHint",
        &json!({
            "textDocument": { "uri": hint_uri },
            "range": range_of(hint_src, "send(message, 42);"),
        }),
    );
    let skip_labels: Vec<&str> = result_array(&skip_resp)
        .iter()
        .filter_map(|h| h.get("label").and_then(Value::as_str))
        .collect();
    assert_eq!(skip_labels, ["count:"]);

    let analysis = server.workspace().analysis();
    assert!(
        inlay_hints::inlay_hints(
            &analysis,
            FileId(9999),
            Range::default(),
            PositionEncoding::Utf16
        )
        .is_empty()
    );
}

#[test]
fn test_code_lens_full_coverage() {
    let Some(mut server) = make_server() else {
        return;
    };

    let compact_uri = "file:///ws/lens/CompactApp.java";
    let compact_src = "void helper() { }\nvoid main() {\n    helper();\n}\n";
    let decls_uri = "file:///ws/lens/AllDecls.java";
    let decls_src = r#"package lens;

public class AllDecls {
    public static class Nested {
        public static void main(String... args) { }
    }
    static class ExtraDimMain {
        public static void main(String args[]) { }
    }
    static class FqnMain {
        public static void main(java.lang.String[] args) { }
    }
    static class BadMainPrim {
        public static void main(int[] args) { }
    }
    static class BadMainScalar {
        public static void main(String arg) { }
    }
    static class BadMainObj {
        public static void main(Object[] args) { }
    }
    void useOnce() {
        Nested n = null;
        System.out.println(n);
    }
}

interface LensIface {
    void act();
}

enum LensEnum {
    A;
    void step() { }
}

@interface LensAnno {
    String value() default "";
}

record LensRecord(int x) {
    int doubled() { return x * 2; }
}
"#;
    let mod_uri = "file:///ws/lens/module-info.java";
    let broken_uri = "file:///ws/lens/BrokenLens.java";

    let _ = open_doc(&mut server, compact_uri, compact_src);
    let _ = open_doc(&mut server, decls_uri, decls_src);
    let _ = open_doc(&mut server, mod_uri, "module lens.mod { }\n");
    let _ = open_doc(
        &mut server,
        broken_uri,
        "package lens;\n+\nclass OkAfter { }\n",
    );

    // Compact source file: `▶ Run` on `void main()` + `"1 reference"` on `helper`.
    let compact_lenses = send_request(
        &mut server,
        10,
        "textDocument/codeLens",
        &json!({ "textDocument": { "uri": compact_uri } }),
    );
    let compact_titles: Vec<&str> = result_array(&compact_lenses)
        .iter()
        .filter_map(|l| l.pointer("/command/title").and_then(Value::as_str))
        .collect();
    assert!(
        compact_titles.contains(&"▶ Run"),
        "compact_titles={compact_titles:?}"
    );
    assert!(
        compact_titles.contains(&"1 reference"),
        "compact_titles={compact_titles:?}"
    );

    // All declaration kinds + nested types + valid/invalid main parameter forms.
    let decl_lenses = send_request(
        &mut server,
        11,
        "textDocument/codeLens",
        &json!({ "textDocument": { "uri": decls_uri } }),
    );
    let decl_arr = result_array(&decl_lenses);
    let run_count = decl_arr
        .iter()
        .filter(|l| l.pointer("/command/command").and_then(Value::as_str) == Some("ristretto.run"))
        .count();
    assert_eq!(
        run_count, 3,
        "expected varargs + extra-dim + FQN main lenses: {decl_arr:?}"
    );
    assert!(
        decl_arr
            .iter()
            .any(|l| l.pointer("/command/title").and_then(Value::as_str) == Some("1 reference"))
    );

    // Modular compilation unit -> empty lenses; TypeDecl::Error skipped cleanly.
    let mod_lenses = send_request(
        &mut server,
        12,
        "textDocument/codeLens",
        &json!({ "textDocument": { "uri": mod_uri } }),
    );
    assert!(result_array(&mod_lenses).is_empty());
    let broken_lenses = send_request(
        &mut server,
        13,
        "textDocument/codeLens",
        &json!({ "textDocument": { "uri": broken_uri } }),
    );
    assert!(!result_array(&broken_lenses).is_empty());

    // Java 21 server: only `public static void main(String[])` is runnable.
    let Some(mut server21) = make_server_with_options(CompilerOptions {
        source_version: SourceVersion::Java21,
        target_version: TargetVersion(SourceVersion::Java21),
        ..CompilerOptions::default()
    }) else {
        return;
    };
    let legacy_uri = "file:///ws/lens21/LegacyMain.java";
    let legacy_src = "public class LegacyMain {\n    public static void main(String[] args) { }\n    void main() { }\n    public void main(String args[]) { }\n    static void main(String... args) { }\n}\n";
    let _ = open_doc(&mut server21, legacy_uri, legacy_src);
    let legacy_lenses = send_request(
        &mut server21,
        20,
        "textDocument/codeLens",
        &json!({ "textDocument": { "uri": legacy_uri } }),
    );
    let legacy_runs = result_array(&legacy_lenses)
        .iter()
        .filter(|l| l.pointer("/command/command").and_then(Value::as_str) == Some("ristretto.run"))
        .count();
    assert_eq!(legacy_runs, 1, "legacy_lenses={legacy_lenses:?}");

    let analysis = server.workspace().analysis();
    let uri = Uri::from_str(decls_uri).expect("uri");
    assert!(
        code_lens::code_lenses(
            &analysis,
            FileId(9999),
            &uri,
            SourceVersion::Java25,
            PositionEncoding::Utf16,
        )
        .is_empty()
    );
}

#[test]
fn test_navigation_full_coverage() {
    let Some(mut server) = make_server() else {
        return;
    };

    let root_uri = "file:///ws/nav/Root.java";
    let root_src = "package nav;\npublic interface Root {\n    String label();\n}\n";
    let unrelated_uri = "file:///ws/nav/Unrelated.java";
    let unrelated_src = "package nav;\npublic interface Unrelated {\n    void ping();\n}\n";
    let left_uri = "file:///ws/nav/Left.java";
    let left_src = "package nav;\npublic interface Left extends Root { }\n";
    let right_uri = "file:///ws/nav/Right.java";
    let right_src = "package nav;\npublic interface Right extends Root { }\n";
    let base_uri = "file:///ws/nav/BaseImpl.java";
    let base_src = r#"package nav;
public class BaseImpl implements Left {
    @Override public String label() { return "base"; }
}
"#;
    let diamond_uri = "file:///ws/nav/Diamond.java";
    let diamond_src = r#"package nav;
public class Diamond extends BaseImpl implements Right {
    @Override public String label() { return "diamond"; }
    public void leafOnly() { }
}
"#;
    let client_uri = "file:///ws/nav/Client.java";
    let client_src = "package nav;
public class Client {
    int field = 1;
    void run() {
        Diamond d = new Diamond();
        Diamond[][] grid = new Diamond[1][1];
        int count = field + 2;
        Root r = d;
        String s = r.label();
        d.leafOnly();
        System.out.println(s + count + grid.length);
    }
}
";

    for (uri, src) in [
        (root_uri, root_src),
        (unrelated_uri, unrelated_src),
        (left_uri, left_src),
        (right_uri, right_src),
        (base_uri, base_src),
        (diamond_uri, diamond_src),
        (client_uri, client_src),
    ] {
        let _ = open_doc(&mut server, uri, src);
    }

    // 1. Goto definition on interface method call and field.
    let def_label = send_request(
        &mut server,
        10,
        "textDocument/definition",
        &json!({ "textDocument": { "uri": client_uri }, "position": pos_of(client_src, "label()") }),
    );
    assert_eq!(
        def_label
            .result
            .as_ref()
            .and_then(|r| r.get("uri"))
            .and_then(Value::as_str),
        Some(root_uri)
    );

    // 2. Type definition: local variable declaration fallback (`d`), 2D array unwrap (`grid`), primitive (`count`).
    let td_decl = send_request(
        &mut server,
        11,
        "textDocument/typeDefinition",
        &json!({ "textDocument": { "uri": client_uri }, "position": pos_of(client_src, "d = new") }),
    );
    assert_eq!(
        td_decl
            .result
            .as_ref()
            .and_then(|r| r.get("uri"))
            .and_then(Value::as_str),
        Some(diamond_uri)
    );
    let td_arr = send_request(
        &mut server,
        12,
        "textDocument/typeDefinition",
        &json!({ "textDocument": { "uri": client_uri }, "position": pos_of(client_src, "grid.length") }),
    );
    assert_eq!(
        td_arr
            .result
            .as_ref()
            .and_then(|r| r.get("uri"))
            .and_then(Value::as_str),
        Some(diamond_uri)
    );
    let td_prim = send_request(
        &mut server,
        13,
        "textDocument/typeDefinition",
        &json!({ "textDocument": { "uri": client_uri }, "position": pos_of(client_src, "count + grid") }),
    );
    assert_eq!(td_prim.result, Some(Value::Null));

    // 3. Implementation: diamond hierarchy type, unrelated type (exercises visited set + transitive walk),
    //    method declaration, method call, leaf method (None), non-method expression (None).
    let impl_root = send_request(
        &mut server,
        14,
        "textDocument/implementation",
        &json!({ "textDocument": { "uri": root_uri }, "position": pos_of(root_src, "Root") }),
    );
    let root_impl_uris = names_of(result_array(&impl_root), "uri");
    for expected in [left_uri, right_uri, base_uri, diamond_uri] {
        assert!(
            root_impl_uris.contains(expected),
            "root_impl_uris={root_impl_uris:?}"
        );
    }

    let impl_unrelated = send_request(
        &mut server,
        15,
        "textDocument/implementation",
        &json!({ "textDocument": { "uri": unrelated_uri }, "position": pos_of(unrelated_src, "Unrelated") }),
    );
    assert_eq!(impl_unrelated.result, Some(Value::Null));

    let impl_method_decl = send_request(
        &mut server,
        16,
        "textDocument/implementation",
        &json!({ "textDocument": { "uri": root_uri }, "position": pos_of(root_src, "label") }),
    );
    let decl_impl_uris = names_of(result_array(&impl_method_decl), "uri");
    assert!(decl_impl_uris.contains(base_uri) && decl_impl_uris.contains(diamond_uri));

    let impl_method_call = send_request(
        &mut server,
        17,
        "textDocument/implementation",
        &json!({ "textDocument": { "uri": client_uri }, "position": pos_of(client_src, "label()") }),
    );
    let call_impl_uris = names_of(result_array(&impl_method_call), "uri");
    assert!(call_impl_uris.contains(base_uri) && call_impl_uris.contains(diamond_uri));

    let impl_leaf = send_request(
        &mut server,
        18,
        "textDocument/implementation",
        &json!({ "textDocument": { "uri": client_uri }, "position": pos_of(client_src, "leafOnly()") }),
    );
    assert_eq!(impl_leaf.result, Some(Value::Null));

    let impl_non_method = send_request(
        &mut server,
        19,
        "textDocument/implementation",
        &json!({ "textDocument": { "uri": client_uri }, "position": pos_of(client_src, "count + grid") }),
    );
    assert_eq!(impl_non_method.result, Some(Value::Null));

    // 4. References with and without declaration + documentHighlight WRITE/READ.
    let refs_with = send_request(
        &mut server,
        20,
        "textDocument/references",
        &json!({
            "textDocument": { "uri": root_uri },
            "position": pos_of(root_src, "label"),
            "context": { "includeDeclaration": true },
        }),
    );
    let refs_without = send_request(
        &mut server,
        21,
        "textDocument/references",
        &json!({
            "textDocument": { "uri": root_uri },
            "position": pos_of(root_src, "label"),
            "context": { "includeDeclaration": false },
        }),
    );
    assert_eq!(
        result_array(&refs_without).len() + 1,
        result_array(&refs_with).len()
    );

    let hl = send_request(
        &mut server,
        22,
        "textDocument/documentHighlight",
        &json!({ "textDocument": { "uri": client_uri }, "position": pos_of(client_src, "count =") }),
    );
    let hl_arr = result_array(&hl);
    assert!(
        hl_arr
            .iter()
            .any(|h| h.get("kind") == Some(&json!(DocumentHighlightKind::WRITE)))
    );
    assert!(
        hl_arr
            .iter()
            .any(|h| h.get("kind") == Some(&json!(DocumentHighlightKind::READ)))
    );

    let analysis = server.workspace().analysis();
    assert!(
        navigation::references(
            &analysis,
            &DocumentStore::new(),
            FileId(9999),
            Position::default(),
            true,
            PositionEncoding::Utf16,
        )
        .is_empty()
    );
    assert!(
        navigation::document_highlights(
            &analysis,
            FileId(9999),
            Position::default(),
            PositionEncoding::Utf16,
        )
        .is_empty()
    );
}

#[test]
fn test_symbols_full_coverage() {
    let Some(mut server) = make_server() else {
        return;
    };

    let all_uri = "file:///ws/sym/AllKinds.java";
    let all_src = r#"package sym;

public class AllKinds {
    public int myField = 1;

    public AllKinds(int v) {
        this.myField = v;
    }

    public void myMethod() {
        Runnable anon = new Runnable() {
            @Override
            public void run() { }
        };
        anon.run();
    }
}

interface SymInterface {
    void ifaceMethod();
}

enum SymEnum {
    ALPHA, BETA;
    int code;
    SymEnum() { this.code = 0; }
    int getCode() { return code; }
}

@interface SymAnno {
    String key() default "";
}

record SymRecord(int id) {
    int getId() { return id; }
}
"#;
    let default_pkg_uri = "file:///ws/DefaultPkgSym.java";
    let default_pkg_src = "public class DefaultPkgSym {\n    int plainField;\n}\n";

    let _ = open_doc(&mut server, all_uri, all_src);
    let _ = open_doc(&mut server, default_pkg_uri, default_pkg_src);

    // Document symbols across class, field, constructor, method, interface, enum, annotation, record.
    let doc_resp = send_request(
        &mut server,
        10,
        "textDocument/documentSymbol",
        &json!({ "textDocument": { "uri": all_uri } }),
    );
    let top_syms = result_array(&doc_resp);
    assert!(
        top_syms
            .iter()
            .any(|s| s.get("kind") == Some(&json!(SymbolKind::CLASS))),
        "expected CLASS: {top_syms:?}"
    );
    assert!(
        top_syms
            .iter()
            .any(|s| s.get("kind") == Some(&json!(SymbolKind::INTERFACE))),
        "expected INTERFACE: {top_syms:?}"
    );
    assert!(
        top_syms
            .iter()
            .any(|s| s.get("kind") == Some(&json!(SymbolKind::ENUM))),
        "expected ENUM: {top_syms:?}"
    );

    let class_children = top_syms
        .iter()
        .find(|s| s.get("name").and_then(Value::as_str) == Some("AllKinds"))
        .and_then(|s| s.get("children"))
        .and_then(Value::as_array)
        .expect("AllKinds children");
    assert!(
        class_children
            .iter()
            .any(|c| c.get("kind") == Some(&json!(SymbolKind::FIELD)))
    );
    assert!(
        class_children
            .iter()
            .any(|c| c.get("kind") == Some(&json!(SymbolKind::CONSTRUCTOR)))
    );
    assert!(
        class_children
            .iter()
            .any(|c| c.get("kind") == Some(&json!(SymbolKind::METHOD)))
    );

    // Workspace symbols with empty query (returns all types, fields, methods, constructors; skips anon class).
    let ws_all = send_request(&mut server, 11, "workspace/symbol", &json!({ "query": "" }));
    let ws_items = result_array(&ws_all);
    let ws_names = names_of(ws_items, "name");
    for expected in [
        "AllKinds",
        "myField",
        "myMethod",
        "SymInterface",
        "SymEnum",
        "SymAnno",
        "SymRecord",
        "DefaultPkgSym",
    ] {
        assert!(ws_names.contains(expected), "ws_names={ws_names:?}");
    }
    assert!(
        ws_items
            .iter()
            .any(|s| s.get("kind") == Some(&json!(SymbolKind::FIELD)))
    );
    assert!(
        ws_items
            .iter()
            .any(|s| s.get("kind") == Some(&json!(SymbolKind::CONSTRUCTOR)))
    );
    assert!(
        ws_items
            .iter()
            .any(|s| s.get("kind") == Some(&json!(SymbolKind::METHOD)))
    );
    assert!(
        ws_items
            .iter()
            .any(|s| s.get("kind") == Some(&json!(SymbolKind::INTERFACE)))
    );
    assert!(
        ws_items
            .iter()
            .any(|s| s.get("kind") == Some(&json!(SymbolKind::ENUM)))
    );
    assert!(ws_items.iter().any(|s| {
        s.get("name").and_then(Value::as_str) == Some("DefaultPkgSym")
            && s.get("containerName").is_none_or(Value::is_null)
    }));

    // Filtered queries (case-insensitive substring match + non-matching query).
    let ws_field = send_request(
        &mut server,
        12,
        "workspace/symbol",
        &json!({ "query": "myfield" }),
    );
    assert!(names_of(result_array(&ws_field), "name").contains("myField"));
    let ws_none = send_request(
        &mut server,
        13,
        "workspace/symbol",
        &json!({ "query": "no_such_symbol_xyz" }),
    );
    assert!(result_array(&ws_none).is_empty());

    let analysis = server.workspace().analysis();
    assert!(matches!(
        symbols::document_symbols(&analysis, FileId(9999), PositionEncoding::Utf16),
        DocumentSymbolResponse::Nested(items) if items.is_empty()
    ));
}

#[test]
fn test_semantic_tokens_full_coverage() {
    let Some(mut server) = make_server() else {
        return;
    };

    let sem_uri = "file:///ws/SemDemo.java";
    let sem_src = r#"package sem;

/**
 * Multi-line Javadoc
 *
 * after blank line
 */
/*
 * Block comment

 * line after empty line
 */
public class SemDemo {
    // single-line comment
    private int fieldVal = 42;
    private double ratio = 3.14;

    public String render(int param) {
        char ch = 'x';
        String block = """
                first line

                third line
                """;
        int[] arr = new int[2];
        int len = arr.length + this.fieldVal + param;
        Runnable r = this::noop;
        r.run();
        return block + ch + len + ratio;
    }

    private void noop() { }
}
"#;
    let _ = open_doc(&mut server, sem_uri, sem_src);

    let resp = send_request(
        &mut server,
        10,
        "textDocument/semanticTokens/full",
        &json!({ "textDocument": { "uri": sem_uri } }),
    );
    let data = resp
        .result
        .as_ref()
        .and_then(|r| r.get("data"))
        .and_then(Value::as_array)
        .expect("semantic token data");
    assert!(
        !data.is_empty() && data.len().is_multiple_of(5),
        "data_len={}",
        data.len()
    );

    let mut seen_types = BTreeSet::new();
    for chunk in data.as_chunks::<5>().0 {
        if let Some(ty_idx) = chunk[3].as_u64() {
            seen_types.insert(ty_idx);
        }
    }
    // Verify Keyword(0), Type(1), Method(2), Property(3), Variable(4), String(5), Number(6), Comment(7).
    for expected in 0..=7u64 {
        assert!(
            seen_types.contains(&expected),
            "missing token type {expected}: {seen_types:?}"
        );
    }

    let legend = semantic::legend();
    assert_eq!(legend.token_types.len(), 9);
    assert_eq!(legend.token_modifiers.len(), 4);

    let analysis = server.workspace().analysis();
    assert!(matches!(
        semantic::semantic_tokens_full(&analysis, FileId(9999), PositionEncoding::Utf16),
        SemanticTokensResult::Tokens(toks) if toks.data.is_empty()
    ));

    let fid = analysis
        .file_id(Path::new("/ws/SemDemo.java"))
        .expect("SemDemo FileId");
    for enc in [PositionEncoding::Utf8, PositionEncoding::Utf32] {
        assert!(matches!(
            semantic::semantic_tokens_full(&analysis, fid, enc),
            SemanticTokensResult::Tokens(toks) if !toks.data.is_empty()
        ));
    }
}

#[test]
fn test_diagnostics_full_coverage() {
    let opts = CompilerOptions {
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        deprecation: true,
        lint: LintOptions {
            all: true,
            ..LintOptions::default()
        },
        ..CompilerOptions::default()
    };
    let Some(mut server) = make_server_with_options(opts) else {
        return;
    };

    let old_uri = "file:///ws/diag/OldApi.java";
    let old_src = "package diag;\npublic class OldApi {\n    @Deprecated\n    public static int OLD_CONST = 7;\n}\n";
    let cycle_uri = "file:///ws/diag/Cycles.java";
    let cycle_src =
        "package diag;\nclass CycleA extends CycleB { }\nclass CycleB extends CycleA { }\n";
    let warn_uri = "file:///ws/diag/WarningsAndDetails.java";
    let warn_src = "package diag;

import java.util.List;

public class WarningsAndDetails {
    void test() {
        int a = OldApi.OLD_CONST;
        int z = 1 / 0;
        int dup = 1;
        int dup = 2;
        List<int> bad = null;
        int missing = noSuchVar;
        System.out.println(a + z + dup + missing + String.valueOf(bad));
    }
}
";

    let _ = open_doc(&mut server, old_uri, old_src);
    let cycle_notifs = open_doc(&mut server, cycle_uri, cycle_src);
    let _ = open_doc(&mut server, warn_uri, warn_src);

    // Published diagnostics for Cycles.java include error severity, note, help, and relatedInformation.
    let published_cycle = cycle_notifs
        .iter()
        .find_map(|msg| match msg {
            OutgoingMessage::Notification(n)
                if n.method == "textDocument/publishDiagnostics"
                    && n.params.get("uri").and_then(Value::as_str) == Some(cycle_uri) =>
            {
                n.params.get("diagnostics").and_then(Value::as_array)
            }
            _ => None,
        })
        .expect("published cycle diagnostics");
    assert!(
        published_cycle.iter().any(|d| {
            let msg = d.get("message").and_then(Value::as_str).unwrap_or("");
            d.get("severity") == Some(&json!(DiagnosticSeverity::ERROR))
                && d.get("source").and_then(Value::as_str) == Some("ristretto")
                && msg.contains("\nnote: ")
                && msg.contains("\nhelp: ")
                && d.get("relatedInformation")
                    .and_then(Value::as_array)
                    .is_some_and(|r| !r.is_empty())
        }),
        "published_cycle={published_cycle:?}"
    );

    // Pull diagnostics for WarningsAndDetails.java cover WARNING severity, DEPRECATED tag,
    // detail lines, help text, and secondary-label relatedInformation.
    let pull = send_request(
        &mut server,
        10,
        "textDocument/diagnostic",
        &json!({ "textDocument": { "uri": warn_uri } }),
    );
    let items = pull
        .result
        .as_ref()
        .and_then(|r| r.get("items"))
        .and_then(Value::as_array)
        .expect("diagnostic items");
    assert!(
        items.iter().any(|d| {
            d.get("severity") == Some(&json!(DiagnosticSeverity::WARNING))
                && d.get("tags")
                    .and_then(Value::as_array)
                    .is_some_and(|tags| tags.contains(&json!(DiagnosticTag::DEPRECATED)))
        }),
        "expected deprecation warning with DEPRECATED tag: {items:?}"
    );
    assert!(
        items.iter().any(|d| {
            d.get("severity") == Some(&json!(DiagnosticSeverity::ERROR))
                && d.get("message")
                    .and_then(Value::as_str)
                    .is_some_and(|m| m.contains("symbol:") || m.contains("required:"))
        }),
        "expected error with detail lines: {items:?}"
    );
    assert!(
        items.iter().any(|d| {
            d.get("relatedInformation")
                .and_then(Value::as_array)
                .is_some_and(|r| !r.is_empty())
        }),
        "expected duplicate variable relatedInformation: {items:?}"
    );

    let analysis = server.workspace().analysis();
    assert!(
        diagnostics::file_diagnostics(
            &analysis,
            &DocumentStore::new(),
            FileId(9999),
            PositionEncoding::Utf16,
        )
        .is_empty()
    );
}
