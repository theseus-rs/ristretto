//! Debug tables, archive lookup and service module descriptors.
use crate::harness::shared_classpath;
use ristretto_classfile::{ClassFile, attributes::Attribute};
use ristretto_compiler::{Compiler, CompilerOptions, DebugInfo, SourceUnit};
use std::sync::Arc;

#[test]
fn debug_attributes_are_independently_controllable() {
    let Some(cp) = shared_classpath() else {
        return;
    };
    for mask in 0..16 {
        let debug = DebugInfo {
            lines: mask & 1 != 0,
            vars: mask & 2 != 0,
            source: mask & 4 != 0,
        };
        let parameters = mask & 8 != 0;
        let c = Compiler::with_classpath(
            CompilerOptions {
                debug_info: debug,
                parameters,
                ..CompilerOptions::default()
            },
            cp.clone(),
        );
        let out = c
            .compile_sources(&[SourceUnit::new(
                "Slice.java",
                "class Slice { int end(int start){\n int end=start+3;\n return end;\n}}",
            )])
            .expect("compile");
        let cf = ClassFile::from_bytes(&out.classes["Slice"]).expect("class file");
        let method = cf
            .methods
            .iter()
            .find(|m| {
                cf.constant_pool
                    .try_get_utf8(m.name_index)
                    .expect("name")
                    .to_rust_string()
                    == "end"
            })
            .expect("method");
        assert_eq!(
            cf.attributes
                .iter()
                .any(|a| matches!(a, Attribute::SourceFile { .. })),
            debug.source
        );
        assert_eq!(
            method.attributes.iter().any(
                |a| matches!(a,Attribute::MethodParameters{parameters,..} if parameters.len()==1)
            ),
            parameters
        );
        let nested = method
            .attributes
            .iter()
            .find_map(|a| match a {
                Attribute::Code { attributes, .. } => Some(attributes),
                _ => None,
            })
            .expect("code");
        assert_eq!(
            nested
                .iter()
                .any(|a| matches!(a, Attribute::LineNumberTable { .. })),
            debug.lines
        );
        assert_eq!(
            nested
                .iter()
                .any(|a| matches!(a, Attribute::LocalVariableTable { .. })),
            debug.vars
        );
    }
}

#[test]
fn archive_binary_signatures_and_access_across_packages() {
    use std::io::Write;
    let Some(cp) = shared_classpath() else {
        return;
    };
    let producer = Compiler::with_classpath(CompilerOptions::default(), cp.clone());
    let api=producer.compile_sources(&[SourceUnit::new("lib/Crate.java",
        "package lib; public class Crate<T>{ public T get(){return null;} public void put(T v){} private int secret; int local; public int id; }")]).expect("library");
    let tmp = tempfile::tempdir().expect("tempdir");
    for ext in ["jar", "zip"] {
        let path = tmp.path().join(format!("api.{ext}"));
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).expect("archive"));
        zip.start_file("lib/Crate.class", zip::write::SimpleFileOptions::default())
            .expect("entry");
        zip.write_all(&api.classes["lib.Crate"])
            .expect("class file");
        drop(zip.finish().expect("archive"));
        let opts = CompilerOptions {
            class_path: vec![path],
            use_default_class_path: false,
            ..CompilerOptions::default()
        };
        let index = cp.with_user_classpath(&opts).expect("index");
        let c = Compiler::with_classpath(opts, Arc::new(index));
        for (body, error) in [
            ("String s=c.get();", None),
            (
                "Integer i=c.get();",
                Some(
                    "incompatible types: java.lang.String cannot be converted to java.lang.Integer",
                ),
            ),
            ("c.put(null);", None),
            ("c.put(3);", Some("no suitable method found for put(int)")),
            ("c.id=1;", None),
            (
                "c.local=1;",
                Some("local is not public in lib.Crate; cannot be accessed from outside package"),
            ),
            (
                "c.secret=1;",
                Some("secret has private access in lib.Crate"),
            ),
        ] {
            let unit = SourceUnit::new(
                "app/Client.java",
                format!("package app; class Client {{void f(lib.Crate<String> c){{{body}}}}}"),
            );
            let out = c.compile_sources(&[unit]);
            if let Some(message) = error {
                super::messages::assert_message(out, message);
            } else {
                assert_eq!(out.expect(body).classes.len(), 1);
            }
        }
    }
}

#[test]
fn module_descriptor_and_service_dependencies() {
    let Some(cp) = shared_classpath() else {
        return;
    };
    let c = Compiler::with_classpath(CompilerOptions::default(), cp);
    let units = [
        SourceUnit::new(
            "module-info.java",
            "module meter { requires java.logging; exports api; opens impl; uses api.Counter; provides api.Counter with impl.Basic; }",
        ),
        SourceUnit::new(
            "api/Counter.java",
            "package api; public interface Counter {int count();}",
        ),
        SourceUnit::new(
            "impl/Basic.java",
            "package impl; public class Basic implements api.Counter {public int count(){return 1;}}",
        ),
    ];
    let out = c.compile_sources(&units).expect("service module");
    assert_eq!(out.classes.len(), 3);
    let cf = ClassFile::from_bytes(&out.classes["module-info"]).expect("descriptor");
    assert!(cf.attributes.iter().any(|a|matches!(a,Attribute::Module{module,..}
        if module.requires.len()==2 && module.exports.len()==1 && module.opens.len()==1 && module.uses.len()==1 && module.provides.len()==1)));
    for (directive, message) in [
        (
            "requires no.such.module;",
            "module not found: no.such.module",
        ),
        (
            "uses api.Missing;",
            "cannot resolve service type api.Missing",
        ),
        (
            "provides api.Counter with impl.Absent;",
            "cannot resolve service type impl.Absent",
        ),
    ] {
        let module = SourceUnit::new(
            "module-info.java",
            format!("module meter {{ {directive} }}"),
        );
        let result = c.compile_sources(&[module, units[1].clone(), units[2].clone()]);
        super::messages::assert_message(result, message);
    }
}
