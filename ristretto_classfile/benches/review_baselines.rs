//! Reproducible microbenchmarks for classfile review follow-ups.
#![expect(
    clippy::expect_used,
    reason = "benchmark fixtures must fail loudly if invalid"
)]
use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
use ristretto_classfile::attributes::{
    Attribute, ExceptionTableEntry, Instruction, StackFrame, VerificationType,
};
use ristretto_classfile::verifiers::bytecode::{
    VerificationCache, VerifierConfig, compute_stack_map, compute_stack_maps, verify_class_cached,
    verify_method,
};
use ristretto_classfile::verifiers::context::{MemberAccess, VerificationContext};
use ristretto_classfile::verifiers::{error, signature};
use ristretto_classfile::{
    ClassFile, Constant, JAVA_5, JAVA_6, JAVA_8, JAVA_21, JavaStr, JavaString, Method,
    MethodAccessFlags,
};
use std::hint::black_box;

// Fixtures use only Object and Throwable; no application hierarchy is resolved.
struct Context;
impl VerificationContext for Context {
    fn verify_member_access(&self, _access: &MemberAccess<'_>) -> error::Result<()> {
        // This fixture models accessible members; access-policy failures have dedicated cases.
        Ok(())
    }

    fn cache_token(&self) -> Option<u64> {
        Some(1)
    }

    fn is_subclass(&self, subclass: &JavaStr, superclass: &JavaStr) -> error::Result<bool> {
        Ok(subclass == superclass
            || superclass == "java/lang/Object"
            || superclass == "java/lang/Throwable")
    }

    fn is_assignable(&self, target: &JavaStr, source: &JavaStr) -> error::Result<bool> {
        self.is_subclass(source, target)
    }

    fn common_superclass(&self, _: &JavaStr, _: &JavaStr) -> error::Result<JavaString> {
        Ok("java/lang/Object".into())
    }
}

fn fixture(method_count: usize, operations: usize, handlers: bool) -> ClassFile<'static> {
    let mut class = ClassFile {
        version: if handlers { JAVA_8 } else { JAVA_5 },
        ..ClassFile::default()
    };
    class.this_class = class.constant_pool.add_class("Benchmark").expect("class");
    class.super_class = class
        .constant_pool
        .add_class("java/lang/Object")
        .expect("superclass");
    let descriptor_index = class.constant_pool.add_utf8("()V").expect("descriptor");
    let code_name = class.constant_pool.add_utf8("Code").expect("Code");
    let stackmap_name = class
        .constant_pool
        .add_utf8("StackMapTable")
        .expect("StackMapTable");
    let throwable = class
        .constant_pool
        .add_class("java/lang/Throwable")
        .expect("Throwable");
    let constant = class
        .constant_pool
        .add(Constant::Integer(42))
        .expect("constant");
    for n in 0..method_count {
        let mut code = Vec::new();
        for _ in 0..operations {
            code.extend([Instruction::Ldc_w(constant), Instruction::Pop]);
        }
        code.push(Instruction::Return);
        let mut attributes = Vec::new();
        let mut exception_table = Vec::new();
        if handlers {
            let handler_pc = u16::try_from(operations * 4 + 1).expect("code size");
            code.extend([Instruction::Pop, Instruction::Return]);
            exception_table.push(ExceptionTableEntry {
                range_pc: 0..handler_pc - 1,
                handler_pc,
                catch_type: 0,
            });
            attributes.push(Attribute::StackMapTable {
                name_index: stackmap_name,
                frames: vec![StackFrame::FullFrame {
                    frame_type: 255,
                    offset_delta: handler_pc,
                    locals: vec![],
                    stack: vec![VerificationType::Object {
                        cpool_index: throwable,
                    }],
                }],
            });
        }
        class.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: class
                .constant_pool
                .add_utf8(["method", &n.to_string()].concat())
                .expect("method name"),
            descriptor_index,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: if handlers { 64 } else { 0 },
                code,
                exception_table,
                attributes,
            }],
        });
    }
    class.verify().expect("valid class fixture");
    class
}

fn benchmarks(c: &mut Criterion) {
    let class = fixture(32, 8, false);
    let mut bytes = Vec::new();
    class.to_bytes(&mut bytes).expect("serialize fixture");
    let config = VerifierConfig::default();
    let cache = VerificationCache::new(true);
    verify_class_cached(&class, &Context, &config, &cache).expect("valid cached fixture");
    c.bench_function("review/parse-borrowed", |b| {
        b.iter(|| ClassFile::from_slice(black_box(&bytes)).expect("parse"));
    });
    c.bench_function("review/parse-owned", |b| {
        b.iter(|| ClassFile::from_bytes(black_box(&bytes)).expect("parse"));
    });
    c.bench_function("review/serialize", |b| {
        b.iter(|| {
            let mut output = Vec::new();
            class.to_bytes(black_box(&mut output)).expect("serialize");
            output
        });
    });
    c.bench_function("review/cache-hit", |b| {
        b.iter(|| {
            verify_class_cached(black_box(&class), &Context, &config, &cache).expect("cache")
        });
    });
    for (name, with_handlers) in [
        ("review/verify-code", false),
        ("review/verify-handlers", true),
    ] {
        let class = fixture(1, 128, with_handlers);
        let method = class.methods.first().expect("method");
        verify_method(&class, method, &Context, &config).expect("valid method fixture");
        c.bench_function(name, |b| {
            b.iter(|| verify_method(black_box(&class), method, &Context, &config).expect("verify"));
        });
    }
    let mut fallback = fixture(1, 128, false);
    fallback.version = JAVA_6;
    if let Some(Attribute::Code { code, .. }) = fallback
        .methods
        .first_mut()
        .and_then(|m| m.attributes.first_mut())
    {
        code.insert(0, Instruction::Goto(3));
    }
    let fallback_method = fallback.methods.first().expect("method");
    let permissive = VerifierConfig::permissive();
    let result =
        verify_method(&fallback, fallback_method, &Context, &permissive).expect("fallback fixture");
    assert_eq!(
        result.path_used,
        ristretto_classfile::verifiers::bytecode::VerificationPath::Inference
    );
    c.bench_function("review/verify-fallback", |b| {
        b.iter(|| {
            verify_method(black_box(&fallback), fallback_method, &Context, &permissive)
                .expect("fallback")
        });
    });
    let signature = "<T:Ljava/lang/Object;>(Ljava/util/Map<Ljava/lang/String;Ljava/util/List<TT;>;>;)Ljava/util/List<TT;>;";
    signature::verify_method_signature(signature).expect("valid signature");
    c.bench_function("review/signature", |b| {
        b.iter(|| signature::verify_method_signature(black_box(signature)).expect("signature"));
    });
    let source = "aβ".repeat(256);
    c.bench_function("review/string-owned", |b| {
        b.iter_batched(
            || source.clone(),
            |s| JavaString::from(black_box(s)),
            BatchSize::SmallInput,
        );
    });
    for (name, source) in [
        ("review/format-ascii", "a".repeat(256)),
        ("review/format-mutf8", "a\0😀".repeat(64)),
    ] {
        let string = JavaString::from(source);
        c.bench_function(name, |b| b.iter(|| format!("{}", black_box(&string))));
    }
}

fn stack_map_fixture(
    descriptor: &str,
    code: &[Instruction],
    early_class: Option<&str>,
    with_tables: bool,
) -> ClassFile<'static> {
    let mut class = ClassFile {
        version: JAVA_21,
        ..ClassFile::default()
    };
    let pool = &mut class.constant_pool;
    class.this_class = pool.add_class("Benchmark").expect("class");
    class.super_class = pool.add_class("java/lang/Object").expect("superclass");
    let descriptor_index = pool.add_utf8(descriptor).expect("descriptor");
    let code_name = pool.add_utf8("Code").expect("Code");
    let table_name = with_tables.then(|| pool.add_utf8("StackMapTable").expect("StackMapTable"));
    if let Some(name) = early_class {
        pool.add_class(name).expect("early class");
    }
    for n in 0..500 {
        let attributes = table_name.map_or_else(Vec::new, |name_index| {
            vec![Attribute::StackMapTable {
                name_index,
                frames: vec![],
            }]
        });
        class.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8(format!("run{n}")).expect("method name"),
            descriptor_index,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 5,
                max_locals: 5,
                code: code.to_vec(),
                exception_table: vec![],
                attributes,
            }],
        });
    }
    class
}

fn pad_stack_map_fixture(
    template: &ClassFile<'static>,
    size: usize,
    append_class: Option<&str>,
) -> ClassFile<'static> {
    let mut class = template.clone();
    let pool = &mut class.constant_pool;
    let reserved = if append_class.is_some() { 2 } else { 0 };
    while pool.len() + reserved < size {
        pool.add_utf8(format!("otherConstant{}", pool.len()))
            .expect("padding");
    }
    if let Some(name) = append_class {
        pool.add_class(name).expect("late class");
    }
    assert_eq!(pool.len(), size);
    class
}

fn compute_all(class: &mut ClassFile<'_>) {
    for index in 0..class.methods.len() {
        compute_stack_map(black_box(class), index, &Context).expect("compute stack map");
    }
}

fn compute_class(class: &mut ClassFile<'_>) {
    compute_stack_maps(black_box(class), &Context).expect("compute stack maps");
}

fn stack_maps(c: &mut Criterion) {
    use Instruction::{Aload_0, Goto, Ifeq, Iload_0, Pop, Return};
    let sizes = [509, 5_509, 20_509];
    let reference_code = [Aload_0, Goto(3), Pop, Return];

    let mut per_method = c.benchmark_group("review/compute-stack-map");
    for (case, template, append_class) in [
        (
            "same",
            stack_map_fixture("(I)V", &[Iload_0, Ifeq(3), Return], None, true),
            None,
        ),
        (
            "object",
            stack_map_fixture("(Ljava/lang/Object;)V", &reference_code, None, true),
            None,
        ),
        (
            "early",
            stack_map_fixture(
                "(Ljava/lang/String;)V",
                &reference_code,
                Some("java/lang/String"),
                true,
            ),
            None,
        ),
        (
            "late",
            stack_map_fixture("(Ljava/lang/String;)V", &reference_code, None, true),
            Some("java/lang/String"),
        ),
        (
            "missing",
            stack_map_fixture("(Ljava/lang/String;)V", &reference_code, None, true),
            None,
        ),
    ] {
        for size in sizes {
            let class = pad_stack_map_fixture(&template, size, append_class);
            let mut check = class.clone();
            compute_all(&mut check);
            check.verify().expect("valid recomputed class");
            per_method.bench_function(BenchmarkId::new(case, size), |b| {
                b.iter_batched_ref(|| class.clone(), compute_all, BatchSize::PerIteration);
            });
        }
    }
    per_method.finish();

    let mut whole_class = c.benchmark_group("review/compute-stack-maps");
    for (case, template, append_class) in [
        (
            "early",
            stack_map_fixture(
                "(Ljava/lang/String;)V",
                &reference_code,
                Some("java/lang/String"),
                false,
            ),
            None,
        ),
        (
            "late",
            stack_map_fixture("(Ljava/lang/String;)V", &reference_code, None, false),
            Some("java/lang/String"),
        ),
        (
            "missing",
            stack_map_fixture("(Ljava/lang/String;)V", &reference_code, None, false),
            None,
        ),
    ] {
        for size in sizes {
            let class = pad_stack_map_fixture(&template, size, append_class);
            let mut check = class.clone();
            compute_class(&mut check);
            check.verify().expect("valid recomputed class");
            whole_class.bench_function(BenchmarkId::new(case, size), |b| {
                b.iter_batched_ref(|| class.clone(), compute_class, BatchSize::PerIteration);
            });
        }
    }
    whole_class.finish();
}

criterion_group! { name = benches; config = Criterion::default(); targets = benchmarks, stack_maps }
criterion_main!(benches);
