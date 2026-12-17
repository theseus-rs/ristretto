//! Annotation processor rounds and isolated parallel compilations.
use crate::harness::shared_classpath;
use parking_lot::Mutex;
use ristretto_compiler::{
    AnnotationProcessorHost, Compiler, CompilerOptions, ProcMode, SourceUnit, ast::CompilationUnit,
};
use std::sync::Arc;

#[derive(Debug, Default)]
struct Generator(Mutex<Vec<usize>>);

impl AnnotationProcessorHost for Generator {
    fn process_round(
        &self,
        units: &[CompilationUnit],
        _: &CompilerOptions,
    ) -> ristretto_compiler::Result<Vec<SourceUnit>> {
        let mut sizes = self.0.lock();
        sizes.push(units.len());
        Ok(match sizes.len() {
            1 => vec![
                SourceUnit::new("Left.java", "class Left extends Root{}"),
                SourceUnit::new("Right.java", "class Right extends Root{}"),
            ],
            2 => vec![SourceUnit::new("Root.java", "class Root {}")],
            _ => Vec::new(),
        })
    }
}

#[test]
fn processor_round_inputs_and_emission() {
    let Some(cp) = shared_classpath() else {
        return;
    };
    for mode in [ProcMode::Only, ProcMode::Full] {
        let host = Arc::new(Generator::default());
        let c = Compiler::with_classpath(
            CompilerOptions {
                proc_mode: mode,
                ..CompilerOptions::default()
            },
            cp.clone(),
        )
        .with_annotation_host(host.clone());
        let out = c
            .compile_sources(&[SourceUnit::new(
                "Tree.java",
                "class Tree {Root a=new Left(), b=new Right();}",
            )])
            .expect("generated dependencies");
        assert_eq!(*host.0.lock(), [1, 2, 1]);
        let names: Vec<_> = out.classes.keys().map(String::as_str).collect();
        if mode == ProcMode::Only {
            assert!(names.is_empty(), "processing only emitted {names:?}");
        } else {
            assert_eq!(names, ["Left", "Right", "Root", "Tree"]);
        }
    }
}

#[test]
fn parallel_batches_do_not_share_source_symbols() {
    let Some(cp) = shared_classpath() else {
        return;
    };
    let compiler = Compiler::with_classpath(
        CompilerOptions {
            threads: 3,
            ..CompilerOptions::default()
        },
        cp,
    );
    std::thread::scope(|scope| {
        for (ty, expr) in [
            ("String", r#""abc""#),
            ("long", "17L"),
            ("byte", "-1"),
            ("Double", "8.0"),
            ("int[]", "new int[4]"),
        ] {
            let compiler = &compiler;
            scope.spawn(move || {
                let mut units = [
                    SourceUnit::new("Api.java", format!("interface Api {{{ty} value();}}")),
                    SourceUnit::new(
                        "Impl.java",
                        format!(
                            "class Impl implements Api {{public {ty} value(){{return {expr};}}}}"
                        ),
                    ),
                    SourceUnit::new(
                        "Client.java",
                        format!("class Client {{{ty} copy(Api item){{return item.value();}}}}"),
                    ),
                    SourceUnit::new("Factory.java", "class Factory {Api api=new Impl();}"),
                ];
                let first = compiler.compile_sources(&units).expect("first batch");
                units.reverse();
                let second = compiler.compile_sources(&units).expect("reordered batch");
                assert_eq!(first.classes.len(), 4);
                assert_eq!(first.classes, second.classes, "{ty}");
                let illegal = SourceUnit::new("Client.java", "class Client {Api missing;}");
                super::messages::assert_message(
                    compiler.compile_sources(&[illegal]),
                    "cannot find symbol",
                );
            });
        }
    });
}
