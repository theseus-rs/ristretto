//! WebAssembly 3.0 binary module encoder for single-function JIT modules.
//!
//! Each compiled Java method emits a minimal standalone `.wasm` module importing:
//! - `(import "env" "memory" (memory 1))`
//! - `(import "env" "__indirect_function_table" (table 0 funcref))`
//! - `(import "env" "__ristretto_exc_tag" (tag (param i64)))` (only when exception unwinding is used)
//!
//! and exporting its compiled entry function as `"f"`.

use ahash::AHashMap;
use cranelift::codegen::ir::{Signature, Type, types};
use wasm_encoder::{
    CodeSection, EntityType, ExportKind, ExportSection, Function, FunctionSection, ImportSection,
    Instruction, MemoryType, Module, RefType, TableType, TagKind, TagType, TypeSection, ValType,
};

/// Deduplicated WebAssembly function signature key `(params, results)`.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct WasmSig {
    pub(crate) params: Vec<ValType>,
    pub(crate) results: Vec<ValType>,
}

impl WasmSig {
    /// Converts a Cranelift [`Signature`] into its WebAssembly value-type signature.
    pub(crate) fn from_clif(sig: &Signature) -> Self {
        let params = sig
            .params
            .iter()
            .map(|p| clif_type_to_wasm(p.value_type))
            .collect();
        let results = sig
            .returns
            .iter()
            .map(|r| clif_type_to_wasm(r.value_type))
            .collect();
        Self { params, results }
    }
}

/// Maps a Cranelift IR scalar or 128-bit vector [`Type`] to its WebAssembly [`ValType`].
///
/// Sub-32-bit CLIF integers (`I8`, `I16`) are stored zero-extended inside Wasm `i32` slots.
#[inline]
pub(crate) fn clif_type_to_wasm(ty: Type) -> ValType {
    if ty == types::I64 {
        ValType::I64
    } else if ty == types::F32 {
        ValType::F32
    } else if ty == types::F64 {
        ValType::F64
    } else if ty.is_vector() && ty.bits() == 128 {
        ValType::V128
    } else {
        ValType::I32
    }
}

/// Deduplicated Wasm type table shared during instruction lowering and module assembly.
#[derive(Debug, Default)]
pub(crate) struct WasmTypeTable {
    sigs: Vec<WasmSig>,
    index: AHashMap<WasmSig, u32>,
}

impl WasmTypeTable {
    /// Interns `sig` and returns its Wasm type index.
    pub(crate) fn intern(&mut self, sig: WasmSig) -> u32 {
        if let Some(&idx) = self.index.get(&sig) {
            return idx;
        }
        let idx = u32::try_from(self.sigs.len()).unwrap_or(u32::MAX);
        self.index.insert(sig.clone(), idx);
        self.sigs.push(sig);
        idx
    }

    /// Interns a Cranelift [`Signature`] and returns its Wasm type index.
    pub(crate) fn intern_clif(&mut self, sig: &Signature) -> u32 {
        self.intern(WasmSig::from_clif(sig))
    }
}

/// Lowered WebAssembly function ready for single- or multi-function module encoding.
pub(crate) struct LoweredWasmFunction {
    pub(crate) type_idx: u32,
    pub(crate) locals: Vec<(u32, ValType)>,
    pub(crate) instructions: Vec<Instruction<'static>>,
}

type HelperTrampolines = (
    AHashMap<(i32, u32), u32>,
    Vec<(u32, Vec<Instruction<'static>>)>,
);

/// Outlines static-slot (`i32.const <slot>; (return_)call_indirect`) helper calls into shared
/// intra-module `call_indirect` trampolines (avoiding cross-instance `return_call_indirect`,
/// which pushes a synthetic `RestoreFrameMode` frame that `WebKit`'s JSPI stack scanner rejects).
/// Dynamic `CallIndirect` sites stay inline so hot polymorphic/megamorphic `CallIc` dispatches
/// avoid extra trampoline overhead.
fn collect_helper_trampolines(
    types: &WasmTypeTable,
    funcs: &[LoweredWasmFunction],
) -> HelperTrampolines {
    let has_loop_or_multi = funcs.len() > 1
        || funcs.iter().any(|f| {
            f.instructions
                .iter()
                .any(|ins| matches!(ins, Instruction::Loop(_)))
        });
    let mut helper_counts: AHashMap<(i32, u32), usize> = AHashMap::default();
    let mut helper_order: Vec<(i32, u32)> = Vec::new();
    for func in funcs {
        let insns = &func.instructions;
        let mut i = 0;
        while let (Some(cur), Some(next)) = (insns.get(i), insns.get(i + 1)) {
            if let (
                Instruction::I32Const(slot),
                Instruction::CallIndirect {
                    type_index,
                    table_index: 0,
                }
                | Instruction::ReturnCallIndirect {
                    type_index,
                    table_index: 0,
                },
            ) = (cur, next)
            {
                let key = (*slot, *type_index);
                let count = helper_counts.entry(key).or_insert_with(|| {
                    helper_order.push(key);
                    0
                });
                *count += 1;
                i += 2;
                continue;
            }
            i += 1;
        }
    }
    let mut tramp_map: AHashMap<(i32, u32), u32> = AHashMap::default();
    let mut trampolines: Vec<(u32, Vec<Instruction<'static>>)> = Vec::new();
    let base_tramp_idx = u32::try_from(funcs.len()).unwrap_or(u32::MAX);
    for (slot, type_index) in helper_order {
        let count = helper_counts.get(&(slot, type_index)).copied().unwrap_or(0);
        if (count >= 2 || has_loop_or_multi)
            && let Some(sig) = types.sigs.get(type_index as usize)
        {
            let tramp_idx = base_tramp_idx + u32::try_from(trampolines.len()).unwrap_or(0);
            tramp_map.insert((slot, type_index), tramp_idx);
            let mut body_insns = Vec::with_capacity(sig.params.len() + 2);
            for p in 0..sig.params.len() {
                body_insns.push(Instruction::LocalGet(u32::try_from(p).unwrap_or(0)));
            }
            body_insns.push(Instruction::I32Const(slot));
            body_insns.push(Instruction::CallIndirect {
                type_index,
                table_index: 0,
            });
            trampolines.push((type_index, body_insns));
        }
    }
    (tramp_map, trampolines)
}

/// Encodes a lowered Wasm function body, rewriting outlined static-slot helper calls into direct
/// intra-module trampoline calls.
fn encode_function_body(
    func: &LoweredWasmFunction,
    tramp_map: &AHashMap<(i32, u32), u32>,
) -> Function {
    let mut body = Function::new(func.locals.iter().copied());
    let insns = &func.instructions;
    let mut i = 0;
    while let Some(ins) = insns.get(i) {
        if let (Instruction::I32Const(slot), Some(next)) = (ins, insns.get(i + 1)) {
            match *next {
                Instruction::CallIndirect {
                    type_index,
                    table_index: 0,
                } => {
                    if let Some(&tramp_idx) = tramp_map.get(&(*slot, type_index)) {
                        body.instruction(&Instruction::Call(tramp_idx));
                        i += 2;
                        continue;
                    }
                }
                Instruction::ReturnCallIndirect {
                    type_index,
                    table_index: 0,
                } => {
                    if let Some(&tramp_idx) = tramp_map.get(&(*slot, type_index)) {
                        body.instruction(&Instruction::ReturnCall(tramp_idx));
                        i += 2;
                        continue;
                    }
                }
                _ => {}
            }
        }
        body.instruction(ins);
        i += 1;
    }
    body.instruction(&Instruction::End);
    body
}

/// Encodes one or more compiled functions sharing a single [`WasmTypeTable`] into a valid `.wasm`
/// module exporting function index `0` as `"f"`.
///
/// Functions `1..funcs.len()` are private intra-module callees invoked via direct Wasm `call` /
/// `return_call`, eliminating cross-instance `call_indirect` and `vmctx` switches while keeping
/// the host `WasmJitHost` single-export ABI unchanged.
pub(crate) fn encode_multi_function_module(
    mut types: WasmTypeTable,
    funcs: &[LoweredWasmFunction],
    import_exc_tag: bool,
) -> Vec<u8> {
    let exc_tag_type_idx = import_exc_tag.then(|| {
        types.intern(WasmSig {
            params: vec![ValType::I64],
            results: Vec::new(),
        })
    });
    let (tramp_map, trampolines) = collect_helper_trampolines(&types, funcs);

    let mut module = Module::new();

    // 1. Type section
    let mut type_sec = TypeSection::new();
    for sig in &types.sigs {
        type_sec
            .ty()
            .function(sig.params.iter().copied(), sig.results.iter().copied());
    }
    module.section(&type_sec);

    // 2. Import section: shared linear memory, shared indirect function table, optional exc tag.
    let mut imports = ImportSection::new();
    imports.import(
        "env",
        "memory",
        EntityType::Memory(MemoryType {
            minimum: 1,
            maximum: None,
            memory64: false,
            shared: false,
            page_size_log2: None,
        }),
    );
    imports.import(
        "env",
        "__indirect_function_table",
        EntityType::Table(TableType {
            element_type: RefType::FUNCREF,
            table64: false,
            minimum: 0,
            maximum: None,
            shared: false,
        }),
    );
    if let Some(tag_type_idx) = exc_tag_type_idx {
        imports.import(
            "env",
            "__ristretto_exc_tag",
            EntityType::Tag(TagType {
                kind: TagKind::Exception,
                func_type_idx: tag_type_idx,
            }),
        );
    }
    module.section(&imports);

    // 3. Function section: all defined functions (`0` = root entry, `1..` = bundled callees,
    //    followed by shared intra-module helper trampolines).
    let mut functions = FunctionSection::new();
    for func in funcs {
        functions.function(func.type_idx);
    }
    for &(type_idx, _) in &trampolines {
        functions.function(type_idx);
    }
    module.section(&functions);

    // 4. Export section: export function 0 as "f".
    let mut exports = ExportSection::new();
    exports.export("f", ExportKind::Func, 0);
    module.section(&exports);

    // 5. Code section: locals + instruction stream + terminating `end` for each function.
    let mut code = CodeSection::new();
    for func in funcs {
        let body = encode_function_body(func, &tramp_map);
        code.function(&body);
    }
    for (_, tramp_insns) in &trampolines {
        let mut body = Function::new([]);
        for ins in tramp_insns {
            body.instruction(ins);
        }
        body.instruction(&Instruction::End);
        code.function(&body);
    }
    module.section(&code);

    module.finish()
}

/// Encodes a single compiled function body and its interned signatures into a valid `.wasm` module.
pub(crate) fn encode_single_function_module(
    types: WasmTypeTable,
    entry_type_idx: u32,
    locals: &[(u32, ValType)],
    instructions: &[Instruction<'static>],
    import_exc_tag: bool,
) -> Vec<u8> {
    encode_multi_function_module(
        types,
        &[LoweredWasmFunction {
            type_idx: entry_type_idx,
            locals: locals.to_vec(),
            instructions: instructions.to_vec(),
        }],
        import_exc_tag,
    )
}
