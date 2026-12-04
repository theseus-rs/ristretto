#![allow(unsafe_code)]
#![expect(
    clippy::cast_sign_loss,
    clippy::cast_possible_truncation,
    clippy::cast_ptr_alignment,
    clippy::cast_lossless,
    clippy::ptr_as_ptr,
    reason = "JIT FFI stubs intentionally use raw pointer casts matching JVM semantics"
)]
#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test helper uses fixture indexing and immediate failure for poisoned test locks"
)]

use ahash::AHashMap;
use ristretto_classfile::attributes::{Attribute, Instruction, MaxLocals, MaxStack};
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags};
use ristretto_jit::{Compiler, Function, Result};
use std::alloc::{Layout, alloc_zeroed};
use std::cell::UnsafeCell;
use std::sync::{Mutex, OnceLock};

/// Creates a function from the given descriptor and instructions.
///
/// # Errors
///
/// If there is an error creating the function
pub fn create_function(descriptor: &str, instructions: &[Instruction]) -> Result<Function> {
    let constant_pool = ConstantPool::default();
    create_function_with_constant_pool(constant_pool, descriptor, instructions)
}

/// Creates a function with the specified constant pool,from the given descriptor and instructions.
///
/// # Errors
///
/// If there is an error creating the function
pub fn create_function_with_constant_pool(
    constant_pool: ConstantPool<'_>,
    descriptor: &str,
    instructions: &[Instruction],
) -> Result<Function> {
    create_function_with_exception_table(constant_pool, descriptor, instructions, Vec::new())
}

/// Creates a function with the specified constant pool, exception table, descriptor, and
/// instructions.
///
/// # Errors
///
/// If there is an error creating the function
pub fn create_function_with_exception_table(
    constant_pool: ConstantPool<'_>,
    descriptor: &str,
    instructions: &[Instruction],
    exception_table: Vec<ristretto_classfile::attributes::ExceptionTableEntry>,
) -> Result<Function> {
    let max_stack =
        instructions.max_stack_with_exception_table(&constant_pool, &exception_table)?;
    create_function_with_limits(
        constant_pool,
        descriptor,
        instructions,
        exception_table,
        max_stack,
    )
}

/// Builds an internal JIT fixture with an explicit stack limit. Reserved opcodes
/// and the JIT's integer representation of legacy return addresses are not valid
/// class-file bytecode and must not be passed through the class-file analyzer.
///
/// # Errors
///
/// Returns an error if the fixture cannot be compiled.
pub fn create_internal_function(
    descriptor: &str,
    instructions: &[Instruction],
    max_stack: u16,
) -> Result<Function> {
    create_function_with_limits(
        ConstantPool::new(),
        descriptor,
        instructions,
        Vec::new(),
        max_stack,
    )
}

fn create_function_with_limits(
    mut constant_pool: ConstantPool<'_>,
    descriptor: &str,
    instructions: &[Instruction],
    exception_table: Vec<ristretto_classfile::attributes::ExceptionTableEntry>,
    test_max_stack: u16,
) -> Result<Function> {
    let class_name_index = constant_pool.add_class("Test")?;
    let code_index = constant_pool.add_utf8("Code")?;
    let test_name_index = constant_pool.add_utf8("test")?;
    let test_descriptor_index = constant_pool.add_utf8(descriptor)?;

    let mut test_method = ristretto_classfile::Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: test_name_index,
        descriptor_index: test_descriptor_index,
        attributes: Vec::new(),
    };
    let test_max_locals = instructions.max_locals(&constant_pool, &test_method)?;
    test_method.attributes.push(Attribute::Code {
        name_index: code_index,
        max_stack: test_max_stack,
        max_locals: test_max_locals,
        code: instructions.to_vec(),
        exception_table,
        attributes: Vec::new(),
    });
    let class_file = ClassFile {
        constant_pool: constant_pool.clone(),
        access_flags: ClassAccessFlags::PUBLIC,
        this_class: class_name_index,
        methods: vec![test_method],
        attributes: Vec::new(),
        ..Default::default()
    };
    let test_method = &class_file.methods[0];

    let symbols = test_runtime_helper_symbols();
    let compiler = Compiler::new()?;
    let function = compiler.compile(&class_file, test_method, &symbols)?;
    Ok(function)
}

// ---------------------------------------------------------------------------
// Test-only runtime helper stubs for JIT array operations.
//
// In production, these are defined in `ristretto_vm` backed by the garbage
// collector. For tests, we use plain `alloc` with a simple layout:
// [i64 length][element data...]
// ---------------------------------------------------------------------------

const HEADER_SIZE: usize = size_of::<i64>();

unsafe fn alloc_array(count: i32, element_size: usize) -> i64 {
    let data_size = count as usize * element_size;
    let total_size = HEADER_SIZE + data_size;
    let layout = Layout::from_size_align(total_size, align_of::<i64>()).expect("invalid layout");
    // SAFETY: `total_size >= HEADER_SIZE` (non-zero) and `layout` has valid `i64` alignment.
    let ptr = unsafe { alloc_zeroed(layout) };
    // SAFETY: `ptr` is non-null, `i64`-aligned, and points to at least `HEADER_SIZE` writable bytes.
    unsafe {
        *(ptr as *mut i64) = count as i64;
    }
    ptr as i64
}

// Fail impossible requests deterministically, without exhausting the test process.
fn alloc_primitive_array(ctx: *const u8, count: i32, element_size: usize) -> i64 {
    if count < 0 || count == i32::MAX {
        set_pending(ctx, next_object_id());
        return 0;
    }
    // SAFETY: `count` is non-negative and bounded (`< i32::MAX`) so the allocation layout is valid.
    unsafe { alloc_array(count, element_size) }
}

extern "C" fn jit_new_bool_array(ctx: *const u8, _bci: i32, count: i32) -> i64 {
    alloc_primitive_array(ctx, count, size_of::<u8>())
}

extern "C" fn jit_new_byte_array(ctx: *const u8, _bci: i32, count: i32) -> i64 {
    alloc_primitive_array(ctx, count, size_of::<i8>())
}

extern "C" fn jit_new_char_array(ctx: *const u8, _bci: i32, count: i32) -> i64 {
    alloc_primitive_array(ctx, count, size_of::<u16>())
}

extern "C" fn jit_new_short_array(ctx: *const u8, _bci: i32, count: i32) -> i64 {
    alloc_primitive_array(ctx, count, size_of::<i16>())
}

extern "C" fn jit_new_int_array(ctx: *const u8, _bci: i32, count: i32) -> i64 {
    alloc_primitive_array(ctx, count, size_of::<i32>())
}

extern "C" fn jit_new_long_array(ctx: *const u8, _bci: i32, count: i32) -> i64 {
    alloc_primitive_array(ctx, count, size_of::<i64>())
}

extern "C" fn jit_new_float_array(ctx: *const u8, _bci: i32, count: i32) -> i64 {
    alloc_primitive_array(ctx, count, size_of::<f32>())
}

extern "C" fn jit_new_double_array(ctx: *const u8, _bci: i32, count: i32) -> i64 {
    alloc_primitive_array(ctx, count, size_of::<f64>())
}

extern "C" fn jit_arraylength(ctx: *const u8, bci: i32, array_ptr: i64) -> i32 {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return Default::default();
    }
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with an `i64` length header at offset 0.
    unsafe { *(array_ptr as *const i64) as i32 }
}

extern "C" fn jit_baload(ctx: *const u8, bci: i32, array_ptr: i64, index: i32) -> i32 {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return Default::default();
    }
    let data = (array_ptr as usize + HEADER_SIZE) as *const i8;
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with in-bounds elements at `HEADER_SIZE`.
    unsafe { *data.add(index as usize) as i32 }
}

extern "C" fn jit_bastore(ctx: *const u8, bci: i32, array_ptr: i64, index: i32, value: i32) {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return Default::default();
    }
    let data = (array_ptr as usize + HEADER_SIZE) as *mut i8;
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with in-bounds writable elements at `HEADER_SIZE`.
    unsafe {
        *data.add(index as usize) = value as i8;
    }
}

extern "C" fn jit_caload(ctx: *const u8, bci: i32, array_ptr: i64, index: i32) -> i32 {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return Default::default();
    }
    let data = (array_ptr as usize + HEADER_SIZE) as *const u16;
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with in-bounds elements at `HEADER_SIZE`.
    unsafe { *data.add(index as usize) as i32 }
}

extern "C" fn jit_castore(ctx: *const u8, bci: i32, array_ptr: i64, index: i32, value: i32) {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return Default::default();
    }
    let data = (array_ptr as usize + HEADER_SIZE) as *mut u16;
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with in-bounds writable elements at `HEADER_SIZE`.
    unsafe {
        *data.add(index as usize) = value as u16;
    }
}

extern "C" fn jit_saload(ctx: *const u8, bci: i32, array_ptr: i64, index: i32) -> i32 {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return Default::default();
    }
    let data = (array_ptr as usize + HEADER_SIZE) as *const i16;
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with in-bounds elements at `HEADER_SIZE`.
    unsafe { *data.add(index as usize) as i32 }
}

extern "C" fn jit_sastore(ctx: *const u8, bci: i32, array_ptr: i64, index: i32, value: i32) {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return Default::default();
    }
    let data = (array_ptr as usize + HEADER_SIZE) as *mut i16;
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with in-bounds writable elements at `HEADER_SIZE`.
    unsafe {
        *data.add(index as usize) = value as i16;
    }
}

extern "C" fn jit_iaload(ctx: *const u8, bci: i32, array_ptr: i64, index: i32) -> i32 {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return Default::default();
    }
    let data = (array_ptr as usize + HEADER_SIZE) as *const i32;
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with in-bounds elements at `HEADER_SIZE`.
    unsafe { *data.add(index as usize) }
}

extern "C" fn jit_iastore(ctx: *const u8, bci: i32, array_ptr: i64, index: i32, value: i32) {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return Default::default();
    }
    let data = (array_ptr as usize + HEADER_SIZE) as *mut i32;
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with in-bounds writable elements at `HEADER_SIZE`.
    unsafe {
        *data.add(index as usize) = value;
    }
}

extern "C" fn jit_laload(ctx: *const u8, bci: i32, array_ptr: i64, index: i32) -> i64 {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return Default::default();
    }
    let data = (array_ptr as usize + HEADER_SIZE) as *const i64;
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with in-bounds elements at `HEADER_SIZE`.
    unsafe { *data.add(index as usize) }
}

extern "C" fn jit_lastore(ctx: *const u8, bci: i32, array_ptr: i64, index: i32, value: i64) {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return Default::default();
    }
    let data = (array_ptr as usize + HEADER_SIZE) as *mut i64;
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with in-bounds writable elements at `HEADER_SIZE`.
    unsafe {
        *data.add(index as usize) = value;
    }
}

extern "C" fn jit_faload(ctx: *const u8, bci: i32, array_ptr: i64, index: i32) -> f32 {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return Default::default();
    }
    let data = (array_ptr as usize + HEADER_SIZE) as *const f32;
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with in-bounds elements at `HEADER_SIZE`.
    unsafe { *data.add(index as usize) }
}

extern "C" fn jit_fastore(ctx: *const u8, bci: i32, array_ptr: i64, index: i32, value: f32) {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return Default::default();
    }
    let data = (array_ptr as usize + HEADER_SIZE) as *mut f32;
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with in-bounds writable elements at `HEADER_SIZE`.
    unsafe {
        *data.add(index as usize) = value;
    }
}

extern "C" fn jit_daload(ctx: *const u8, bci: i32, array_ptr: i64, index: i32) -> f64 {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return Default::default();
    }
    let data = (array_ptr as usize + HEADER_SIZE) as *const f64;
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with in-bounds elements at `HEADER_SIZE`.
    unsafe { *data.add(index as usize) }
}

extern "C" fn jit_dastore(ctx: *const u8, bci: i32, array_ptr: i64, index: i32, value: f64) {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return Default::default();
    }
    let data = (array_ptr as usize + HEADER_SIZE) as *mut f64;
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with in-bounds writable elements at `HEADER_SIZE`.
    unsafe {
        *data.add(index as usize) = value;
    }
}

extern "C" fn jit_aaload(ctx: *const u8, bci: i32, array_ptr: i64, index: i32) -> i64 {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return Default::default();
    }
    let data = (array_ptr as usize + HEADER_SIZE) as *const i64;
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with in-bounds elements at `HEADER_SIZE`.
    unsafe { *data.add(index as usize) }
}

extern "C" fn jit_aastore(ctx: *const u8, bci: i32, array_ptr: i64, index: i32, value: i64) {
    if array_ptr == 0 {
        jit_throw_npe(ctx, bci);
        return;
    }

    let data = (array_ptr as usize + HEADER_SIZE) as *mut i64;
    // SAFETY: non-null `array_ptr` was allocated by `alloc_array` with in-bounds writable elements at `HEADER_SIZE`.
    unsafe {
        *data.add(index as usize) = value;
    }
}

fn test_runtime_helper_symbols() -> Vec<(&'static str, *const u8)> {
    let mut symbols = vec![
        ("jit_new_bool_array", jit_new_bool_array as *const u8),
        ("jit_new_byte_array", jit_new_byte_array as *const u8),
        ("jit_new_char_array", jit_new_char_array as *const u8),
        ("jit_new_short_array", jit_new_short_array as *const u8),
        ("jit_new_int_array", jit_new_int_array as *const u8),
        ("jit_new_long_array", jit_new_long_array as *const u8),
        ("jit_new_float_array", jit_new_float_array as *const u8),
        ("jit_new_double_array", jit_new_double_array as *const u8),
        ("jit_arraylength", jit_arraylength as *const u8),
        ("jit_baload", jit_baload as *const u8),
        ("jit_bastore", jit_bastore as *const u8),
        ("jit_caload", jit_caload as *const u8),
        ("jit_castore", jit_castore as *const u8),
        ("jit_saload", jit_saload as *const u8),
        ("jit_sastore", jit_sastore as *const u8),
        ("jit_iaload", jit_iaload as *const u8),
        ("jit_iastore", jit_iastore as *const u8),
        ("jit_laload", jit_laload as *const u8),
        ("jit_lastore", jit_lastore as *const u8),
        ("jit_faload", jit_faload as *const u8),
        ("jit_fastore", jit_fastore as *const u8),
        ("jit_daload", jit_daload as *const u8),
        ("jit_dastore", jit_dastore as *const u8),
        ("jit_aaload", jit_aaload as *const u8),
        ("jit_aastore", jit_aastore as *const u8),
    ];
    symbols.extend(new_helper_symbols());
    symbols
}

// ---------------------------------------------------------------------------
// Test-only runtime helper stubs for JIT field, allocation, and type-check ops.
//
// The production implementations live in `ristretto_vm` and use the GC-managed
// object model. The stubs below mirror the helper ABI declared in
// `runtime_helpers.rs` using simple in-memory bookkeeping so that the JIT
// emitter's codegen can be exercised end-to-end in unit tests.
// ---------------------------------------------------------------------------

/// Tagged representation of a stored field value.
#[derive(Clone, Copy, Debug)]
pub enum TestFieldValue {
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Object(i64),
}

/// A test-only context passed as the JIT context pointer. Holds a pending
/// exception slot that helpers can read and write, plus a class-id namespace
/// (sentinel values used to model instanceof checks).
#[derive(Debug)]
pub struct TestContext {
    pending_exception: UnsafeCell<i64>,
}

impl TestContext {
    #[must_use]
    pub fn new() -> Self {
        Self {
            pending_exception: UnsafeCell::new(0),
        }
    }

    #[must_use]
    pub fn as_ptr(&self) -> *const u8 {
        std::ptr::from_ref(self).cast::<u8>()
    }

    pub fn pending_exception(&self) -> i64 {
        // SAFETY: `TestContext` is accessed only on the single thread running the test invocation.
        unsafe { *self.pending_exception.get() }
    }

    pub fn clear_pending(&self) {
        // SAFETY: `TestContext` is accessed only on the single thread running the test invocation.
        unsafe {
            *self.pending_exception.get() = 0;
        }
    }
}

impl Default for TestContext {
    fn default() -> Self {
        Self::new()
    }
}

/// Key: (`ctx_ptr`, `cp_field_ref_index`). The ctx pointer namespaces storage by
/// `TestContext` instance so concurrently-running tests cannot observe each other's
/// writes when they happen to receive identical CP indices.
fn static_storage() -> &'static Mutex<AHashMap<(usize, u32), TestFieldValue>> {
    static STATIC: OnceLock<Mutex<AHashMap<(usize, u32), TestFieldValue>>> = OnceLock::new();
    STATIC.get_or_init(|| Mutex::new(AHashMap::new()))
}

/// Key: (`obj_ptr`, `cp_field_ref_index`). Instance fields keyed on object identity.
fn instance_storage() -> &'static Mutex<AHashMap<(i64, u32), TestFieldValue>> {
    static STORAGE: OnceLock<Mutex<AHashMap<(i64, u32), TestFieldValue>>> = OnceLock::new();
    STORAGE.get_or_init(|| Mutex::new(AHashMap::new()))
}

/// Monotonically increasing object-id allocator for test new/anewarray/multianewarray helpers.
fn next_object_id() -> i64 {
    use std::sync::atomic::{AtomicI64, Ordering};
    static NEXT: AtomicI64 = AtomicI64::new(1);
    NEXT.fetch_add(1, Ordering::SeqCst)
}

fn set_pending(ctx: *const u8, value: i64) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: ctx points at a TestContext for the duration of the test.
    let ctx = unsafe { &*(ctx as *const TestContext) };
    // SAFETY: single-threaded test callback has exclusive access to `pending_exception`.
    unsafe {
        *ctx.pending_exception.get() = value;
    }
}

fn pending(ctx: *const u8) -> i64 {
    if ctx.is_null() {
        return 0;
    }
    // SAFETY: non-null `ctx` points at a live, aligned `TestContext` for the duration of the test.
    let ctx = unsafe { &*(ctx as *const TestContext) };
    // SAFETY: single-threaded test callback has non-conflicting access to `pending_exception`.
    unsafe { *ctx.pending_exception.get() }
}

extern "C" fn jit_new(_ctx: *const u8, _bci: i32, _cp_class_index: i32) -> i64 {
    next_object_id()
}

extern "C" fn jit_anewarray(_ctx: *const u8, _bci: i32, _cp_class_index: i32, count: i32) -> i64 {
    // SAFETY: test invokes `anewarray` with a non-negative `count` for `i64` object reference slots.
    unsafe { alloc_array(count, size_of::<i64>()) }
}

extern "C" fn jit_multianewarray(
    _ctx: *const u8,
    _bci: i32,
    _cp_class_index: i32,
    dims_ptr: *const i32,
    dims_len: i32,
) -> i64 {
    // For tests, just allocate a 1-D array sized to the outermost dimension.
    if dims_len == 0 {
        return 0;
    }
    // SAFETY: `dims_len > 0` guarantees `dims_ptr` points to at least one initialized `i32` dimension.
    let outermost = unsafe { *dims_ptr };
    // SAFETY: test passes a valid non-negative outermost dimension for `i64` array elements.
    unsafe { alloc_array(outermost, size_of::<i64>()) }
}

extern "C" fn jit_getstatic_int(ctx: *const u8, _bci: i32, field_ref: i32) -> i32 {
    let value = static_storage()
        .lock()
        .expect("test")
        .get(&(ctx as usize, field_ref as u32))
        .copied();
    match value {
        Some(TestFieldValue::Int(v)) => v,
        _ => 0,
    }
}

extern "C" fn jit_getstatic_long(ctx: *const u8, _bci: i32, field_ref: i32) -> i64 {
    let value = static_storage()
        .lock()
        .expect("test")
        .get(&(ctx as usize, field_ref as u32))
        .copied();
    match value {
        Some(TestFieldValue::Long(v)) => v,
        _ => 0,
    }
}

extern "C" fn jit_getstatic_float(ctx: *const u8, _bci: i32, field_ref: i32) -> f32 {
    let value = static_storage()
        .lock()
        .expect("test")
        .get(&(ctx as usize, field_ref as u32))
        .copied();
    match value {
        Some(TestFieldValue::Float(v)) => v,
        _ => 0.0,
    }
}

extern "C" fn jit_getstatic_double(ctx: *const u8, _bci: i32, field_ref: i32) -> f64 {
    let value = static_storage()
        .lock()
        .expect("test")
        .get(&(ctx as usize, field_ref as u32))
        .copied();
    match value {
        Some(TestFieldValue::Double(v)) => v,
        _ => 0.0,
    }
}

extern "C" fn jit_getstatic_object(ctx: *const u8, _bci: i32, field_ref: i32) -> i64 {
    let value = static_storage()
        .lock()
        .expect("test")
        .get(&(ctx as usize, field_ref as u32))
        .copied();
    match value {
        Some(TestFieldValue::Object(v)) => v,
        _ => 0,
    }
}

extern "C" fn jit_putstatic_int(ctx: *const u8, _bci: i32, field_ref: i32, value: i32) {
    static_storage()
        .lock()
        .expect("test")
        .insert((ctx as usize, field_ref as u32), TestFieldValue::Int(value));
}

extern "C" fn jit_putstatic_long(ctx: *const u8, _bci: i32, field_ref: i32, value: i64) {
    static_storage().lock().expect("test").insert(
        (ctx as usize, field_ref as u32),
        TestFieldValue::Long(value),
    );
}

extern "C" fn jit_putstatic_float(ctx: *const u8, _bci: i32, field_ref: i32, value: f32) {
    static_storage().lock().expect("test").insert(
        (ctx as usize, field_ref as u32),
        TestFieldValue::Float(value),
    );
}

extern "C" fn jit_putstatic_double(ctx: *const u8, _bci: i32, field_ref: i32, value: f64) {
    static_storage().lock().expect("test").insert(
        (ctx as usize, field_ref as u32),
        TestFieldValue::Double(value),
    );
}

extern "C" fn jit_putstatic_object(ctx: *const u8, _bci: i32, field_ref: i32, value: i64) {
    static_storage().lock().expect("test").insert(
        (ctx as usize, field_ref as u32),
        TestFieldValue::Object(value),
    );
}

extern "C" fn jit_getfield_int(ctx: *const u8, _bci: i32, field_ref: i32, obj: i64) -> i32 {
    if obj == 0 {
        set_pending(ctx, next_object_id());
        return 0;
    }
    let value = instance_storage()
        .lock()
        .expect("test")
        .get(&(obj, field_ref as u32))
        .copied();
    match value {
        Some(TestFieldValue::Int(v)) => v,
        _ => 0,
    }
}

extern "C" fn jit_getfield_long(ctx: *const u8, _bci: i32, field_ref: i32, obj: i64) -> i64 {
    if obj == 0 {
        set_pending(ctx, next_object_id());
        return 0;
    }
    let value = instance_storage()
        .lock()
        .expect("test")
        .get(&(obj, field_ref as u32))
        .copied();
    match value {
        Some(TestFieldValue::Long(v)) => v,
        _ => 0,
    }
}

extern "C" fn jit_getfield_float(ctx: *const u8, _bci: i32, field_ref: i32, obj: i64) -> f32 {
    if obj == 0 {
        set_pending(ctx, next_object_id());
        return 0.0;
    }
    let value = instance_storage()
        .lock()
        .expect("test")
        .get(&(obj, field_ref as u32))
        .copied();
    match value {
        Some(TestFieldValue::Float(v)) => v,
        _ => 0.0,
    }
}

extern "C" fn jit_getfield_double(ctx: *const u8, _bci: i32, field_ref: i32, obj: i64) -> f64 {
    if obj == 0 {
        set_pending(ctx, next_object_id());
        return 0.0;
    }
    let value = instance_storage()
        .lock()
        .expect("test")
        .get(&(obj, field_ref as u32))
        .copied();
    match value {
        Some(TestFieldValue::Double(v)) => v,
        _ => 0.0,
    }
}

extern "C" fn jit_getfield_object(ctx: *const u8, _bci: i32, field_ref: i32, obj: i64) -> i64 {
    if obj == 0 {
        set_pending(ctx, next_object_id());
        return 0;
    }
    let value = instance_storage()
        .lock()
        .expect("test")
        .get(&(obj, field_ref as u32))
        .copied();
    match value {
        Some(TestFieldValue::Object(v)) => v,
        _ => 0,
    }
}

extern "C" fn jit_putfield_int(ctx: *const u8, _bci: i32, field_ref: i32, obj: i64, value: i32) {
    if obj == 0 {
        set_pending(ctx, next_object_id());
        return;
    }
    instance_storage()
        .lock()
        .expect("test")
        .insert((obj, field_ref as u32), TestFieldValue::Int(value));
}

extern "C" fn jit_putfield_long(ctx: *const u8, _bci: i32, field_ref: i32, obj: i64, value: i64) {
    if obj == 0 {
        set_pending(ctx, next_object_id());
        return;
    }
    instance_storage()
        .lock()
        .expect("test")
        .insert((obj, field_ref as u32), TestFieldValue::Long(value));
}

extern "C" fn jit_putfield_float(ctx: *const u8, _bci: i32, field_ref: i32, obj: i64, value: f32) {
    if obj == 0 {
        set_pending(ctx, next_object_id());
        return;
    }
    instance_storage()
        .lock()
        .expect("test")
        .insert((obj, field_ref as u32), TestFieldValue::Float(value));
}

extern "C" fn jit_putfield_double(ctx: *const u8, _bci: i32, field_ref: i32, obj: i64, value: f64) {
    if obj == 0 {
        set_pending(ctx, next_object_id());
        return;
    }
    instance_storage()
        .lock()
        .expect("test")
        .insert((obj, field_ref as u32), TestFieldValue::Double(value));
}

extern "C" fn jit_putfield_object(ctx: *const u8, _bci: i32, field_ref: i32, obj: i64, value: i64) {
    if obj == 0 {
        set_pending(ctx, next_object_id());
        return;
    }
    instance_storage()
        .lock()
        .expect("test")
        .insert((obj, field_ref as u32), TestFieldValue::Object(value));
}

/// Test-only checkcast: succeeds unless `cp_class_index` is 0xFFFF, in which case it sets a
/// pending exception. This is sufficient to exercise the JIT's pending exception check path.
extern "C" fn jit_checkcast(ctx: *const u8, _bci: i32, _obj: i64, cp_class_index: i32) -> i32 {
    if cp_class_index == 0xFFFF {
        set_pending(ctx, next_object_id());
        return 0;
    }
    1
}

/// Test-only instanceof: returns 1 if `obj != 0` and `cp_class_index != 0`, else 0.
extern "C" fn jit_instanceof(_ctx: *const u8, _bci: i32, obj: i64, cp_class_index: i32) -> i32 {
    i32::from(obj != 0 && cp_class_index != 0)
}

extern "C" fn jit_athrow(ctx: *const u8, _bci: i32, obj: i64) {
    set_pending(ctx, if obj == 0 { next_object_id() } else { obj });
}

extern "C" fn jit_pending_exception(ctx: *const u8) -> i64 {
    pending(ctx)
}

// Backend fixtures use synthetic references. Live VM tests exercise ownership.
extern "C" fn jit_publish_frame_roots(_ctx: *const u8, _roots: *const i64, _count: i32) -> i32 {
    1
}

/// Test-stub semantics: the pending exception's class is the pending exception pointer cast to
/// u16. Tests that exercise typed handlers should throw an object whose pointer value equals the
/// `catch_type` CP class index they want to match. `catch_type == 0` is always a catch-all and
/// is handled by the JIT without calling this helper.
extern "C" fn jit_exception_matches(ctx: *const u8, cp_class_index: i32) -> i32 {
    let pending = pending(ctx);
    if pending == 0 {
        return 0;
    }
    // The catch-all case (cp_class_index == 0) is handled in the JIT without calling this helper;
    // if it ever is called here, match unconditionally.
    if cp_class_index == 0 {
        return 1;
    }
    i32::from(pending == i64::from(cp_class_index))
}

extern "C" fn jit_take_pending_exception(ctx: *const u8) -> i64 {
    // SAFETY: ctx points at a TestContext for the duration of the test.
    let test_ctx = unsafe { &*(ctx as *const TestContext) };
    // SAFETY: single-threaded test callback has exclusive access to `pending_exception`.
    let value = unsafe { *test_ctx.pending_exception.get() };
    // SAFETY: single-threaded test callback has exclusive access to `pending_exception`.
    unsafe {
        *test_ctx.pending_exception.get() = 0;
    }
    value
}

extern "C" fn jit_throw_npe(ctx: *const u8, _bci: i32) {
    // SAFETY: ctx points at a TestContext for the duration of the test.
    let test_ctx = unsafe { &*(ctx as *const TestContext) };
    // SAFETY: single-threaded test callback has exclusive access to `pending_exception`.
    unsafe {
        *test_ctx.pending_exception.get() = -1;
    }
}

// Synthetic identity only: actual string/class semantics live in VM tests.
extern "C" fn jit_load_constant(_ctx: *const u8, _bci: i32, index: i32) -> i64 {
    i64::from(index)
}

fn new_helper_symbols() -> Vec<(&'static str, *const u8)> {
    vec![
        ("jit_new", jit_new as *const u8),
        ("jit_anewarray", jit_anewarray as *const u8),
        ("jit_multianewarray", jit_multianewarray as *const u8),
        ("jit_getstatic_int", jit_getstatic_int as *const u8),
        ("jit_getstatic_long", jit_getstatic_long as *const u8),
        ("jit_getstatic_float", jit_getstatic_float as *const u8),
        ("jit_getstatic_double", jit_getstatic_double as *const u8),
        ("jit_getstatic_object", jit_getstatic_object as *const u8),
        ("jit_putstatic_int", jit_putstatic_int as *const u8),
        ("jit_putstatic_long", jit_putstatic_long as *const u8),
        ("jit_putstatic_float", jit_putstatic_float as *const u8),
        ("jit_putstatic_double", jit_putstatic_double as *const u8),
        ("jit_putstatic_object", jit_putstatic_object as *const u8),
        ("jit_getfield_int", jit_getfield_int as *const u8),
        ("jit_getfield_long", jit_getfield_long as *const u8),
        ("jit_getfield_float", jit_getfield_float as *const u8),
        ("jit_getfield_double", jit_getfield_double as *const u8),
        ("jit_getfield_object", jit_getfield_object as *const u8),
        ("jit_putfield_int", jit_putfield_int as *const u8),
        ("jit_putfield_long", jit_putfield_long as *const u8),
        ("jit_putfield_float", jit_putfield_float as *const u8),
        ("jit_putfield_double", jit_putfield_double as *const u8),
        ("jit_putfield_object", jit_putfield_object as *const u8),
        ("jit_load_constant", jit_load_constant as *const u8),
        ("jit_checkcast", jit_checkcast as *const u8),
        ("jit_instanceof", jit_instanceof as *const u8),
        ("jit_athrow", jit_athrow as *const u8),
        ("jit_pending_exception", jit_pending_exception as *const u8),
        (
            "jit_publish_frame_roots",
            jit_publish_frame_roots as *const u8,
        ),
        (
            "jit_take_pending_exception",
            jit_take_pending_exception as *const u8,
        ),
        ("jit_exception_matches", jit_exception_matches as *const u8),
        ("jit_throw_npe", jit_throw_npe as *const u8),
    ]
}
