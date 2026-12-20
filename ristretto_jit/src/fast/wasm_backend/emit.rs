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

/// Encodes a single compiled function body and its interned signatures into a valid `.wasm` module.
pub(crate) fn encode_single_function_module(
    mut types: WasmTypeTable,
    entry_type_idx: u32,
    locals: &[(u32, ValType)],
    instructions: &[Instruction<'_>],
    import_exc_tag: bool,
) -> Vec<u8> {
    let exc_tag_type_idx = import_exc_tag.then(|| {
        types.intern(WasmSig {
            params: vec![ValType::I64],
            results: Vec::new(),
        })
    });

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

    // 3. Function section: 1 defined function (index 0 since no functions are imported).
    let mut functions = FunctionSection::new();
    functions.function(entry_type_idx);
    module.section(&functions);

    // 4. Export section: export function 0 as "f".
    let mut exports = ExportSection::new();
    exports.export("f", ExportKind::Func, 0);
    module.section(&exports);

    // 5. Code section: locals + instruction stream + terminating `end`.
    let mut body = Function::new(locals.iter().copied());
    for ins in instructions {
        body.instruction(ins);
    }
    body.instruction(&Instruction::End);

    let mut code = CodeSection::new();
    code.function(&body);
    module.section(&code);

    module.finish()
}
