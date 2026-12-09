//! C-ABI JNI types, constants, and function tables matching `jni.h` (JNI 1.1 through JNI 24).

#![expect(
    unsafe_code,
    reason = "C-ABI JNI function table and union definitions match jni.h layout"
)]
#![expect(
    non_camel_case_types,
    reason = "C-ABI JNI type aliases mirror jni.h nomenclature"
)]

use std::ffi::{VaList, c_char, c_double, c_float, c_int, c_void};
use std::fmt::{self, Debug, Formatter};

/// JNI `jboolean` (`unsigned char`).
pub type jboolean = u8;
/// JNI `jbyte` (`signed char`).
pub type jbyte = i8;
/// JNI `jchar` (`unsigned short`).
pub type jchar = u16;
/// JNI `jshort` (`short`).
pub type jshort = i16;
/// JNI `jint` (`int32_t`).
pub type jint = i32;
/// JNI `jlong` (`int64_t`).
pub type jlong = i64;
/// JNI `jfloat` (`float`).
pub type jfloat = c_float;
/// JNI `jdouble` (`double`).
pub type jdouble = c_double;
/// JNI `jsize` (`jint`).
pub type jsize = jint;

/// Opaque JNI object reference (`jobject`).
pub type jobject = *mut c_void;
/// Opaque JNI class reference (`jclass`).
pub type jclass = jobject;
/// Opaque JNI throwable reference (`jthrowable`).
pub type jthrowable = jobject;
/// Opaque JNI string reference (`jstring`).
pub type jstring = jobject;
/// Opaque JNI array reference (`jarray`).
pub type jarray = jobject;
/// Opaque JNI boolean array reference (`jbooleanArray`).
pub type jbooleanArray = jarray;
/// Opaque JNI byte array reference (`jbyteArray`).
pub type jbyteArray = jarray;
/// Opaque JNI char array reference (`jcharArray`).
pub type jcharArray = jarray;
/// Opaque JNI short array reference (`jshortArray`).
pub type jshortArray = jarray;
/// Opaque JNI int array reference (`jintArray`).
pub type jintArray = jarray;
/// Opaque JNI long array reference (`jlongArray`).
pub type jlongArray = jarray;
/// Opaque JNI float array reference (`jfloatArray`).
pub type jfloatArray = jarray;
/// Opaque JNI double array reference (`jdoubleArray`).
pub type jdoubleArray = jarray;
/// Opaque JNI object array reference (`jobjectArray`).
pub type jobjectArray = jarray;
/// Opaque JNI weak global reference (`jweak`).
pub type jweak = jobject;
/// Opaque JNI field identifier (`jfieldID`).
pub type jfieldID = *mut c_void;
/// Opaque JNI method identifier (`jmethodID`).
pub type jmethodID = *mut c_void;
/// C-ABI `JNIEnv` pointer (`const struct JNINativeInterface_ *`).
pub type JNIEnv = *const JniNativeInterface;
/// C-ABI `JavaVM` pointer (`const struct JNIInvokeInterface_ *`).
pub type JavaVM = *const JniInvokeInterface;

/// `JNI_FALSE` constant.
pub const JNI_FALSE: jboolean = 0;
/// `JNI_TRUE` constant.
pub const JNI_TRUE: jboolean = 1;

/// JNI return code: success.
pub const JNI_OK: jint = 0;
/// JNI return code: unknown error.
pub const JNI_ERR: jint = -1;
/// JNI return code: thread detached from the VM.
pub const JNI_EDETACHED: jint = -2;
/// JNI return code: JNI version error.
pub const JNI_EVERSION: jint = -3;
/// JNI return code: not enough memory.
pub const JNI_ENOMEM: jint = -4;
/// JNI return code: VM already created.
pub const JNI_EEXIST: jint = -5;
/// JNI return code: invalid arguments.
pub const JNI_EINVAL: jint = -6;

/// `Release<PrimitiveType>ArrayElements` mode: copy back without freeing buffer.
pub const JNI_COMMIT: jint = 1;
/// `Release<PrimitiveType>ArrayElements` mode: free buffer without copying back.
pub const JNI_ABORT: jint = 2;

/// JNI 1.1 version constant.
pub const JNI_VERSION_1_1: jint = 0x0001_0001;
/// JNI 1.2 version constant.
pub const JNI_VERSION_1_2: jint = 0x0001_0002;
/// JNI 1.4 version constant.
pub const JNI_VERSION_1_4: jint = 0x0001_0004;
/// JNI 1.6 version constant.
pub const JNI_VERSION_1_6: jint = 0x0001_0006;
/// JNI 1.8 version constant.
pub const JNI_VERSION_1_8: jint = 0x0001_0008;
/// JNI 9 version constant.
pub const JNI_VERSION_9: jint = 0x0009_0000;
/// JNI 10 version constant.
pub const JNI_VERSION_10: jint = 0x000a_0000;
/// JNI 19 version constant.
pub const JNI_VERSION_19: jint = 0x0013_0000;
/// JNI 20 version constant.
pub const JNI_VERSION_20: jint = 0x0014_0000;
/// JNI 21 version constant.
pub const JNI_VERSION_21: jint = 0x0015_0000;
/// JNI 24 version constant.
pub const JNI_VERSION_24: jint = 0x0018_0000;

/// Return values for `GetObjectRefType`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JObjectRefType {
    /// Invalid or null reference.
    Invalid = 0,
    /// Local reference.
    Local = 1,
    /// Global reference.
    Global = 2,
    /// Weak global reference.
    WeakGlobal = 3,
}

/// C-ABI `jvalue` union used by `Call*MethodA` and `NewObjectA`.
#[repr(C)]
#[derive(Clone, Copy)]
pub union JValue {
    /// `jboolean` field.
    pub z: jboolean,
    /// `jbyte` field.
    pub b: jbyte,
    /// `jchar` field.
    pub c: jchar,
    /// `jshort` field.
    pub s: jshort,
    /// `jint` field.
    pub i: jint,
    /// `jlong` field.
    pub j: jlong,
    /// `jfloat` field.
    pub f: jfloat,
    /// `jdouble` field.
    pub d: jdouble,
    /// `jobject` field.
    pub l: jobject,
}

impl Debug for JValue {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        // Do not read union payload bytes because narrower variants leave upper bytes
        // uninitialized (reading `self.j` would be Undefined Behavior).
        f.debug_struct("JValue").finish_non_exhaustive()
    }
}

/// C-ABI `JNINativeMethod` struct passed to `RegisterNatives`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct JniNativeMethod {
    /// Method name (MUTF-8 C string).
    pub name: *mut c_char,
    /// Method descriptor (MUTF-8 C string).
    pub signature: *mut c_char,
    /// Native function pointer.
    pub fn_ptr: *mut c_void,
}

/// C-ABI `JavaVMOption` struct passed inside `JavaVMInitArgs`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct JavaVmOption {
    /// Option string (e.g. `-Djava.class.path=.`).
    pub option_string: *mut c_char,
    /// Optional extra payload (e.g. `vfprintf`, `exit`, `abort` hooks).
    pub extra_info: *mut c_void,
}

/// C-ABI `JavaVMInitArgs` struct passed to `JNI_CreateJavaVM` and `JNI_GetDefaultJavaVMInitArgs`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct JavaVmInitArgs {
    /// Requested JNI version (must be at least `JNI_VERSION_1_2`).
    pub version: jint,
    /// Number of entries in `options`.
    pub n_options: jint,
    /// Pointer to array of `JavaVmOption`.
    pub options: *mut JavaVmOption,
    /// Whether unrecognized options should be ignored (`JNI_TRUE`) or rejected (`JNI_FALSE`).
    pub ignore_unrecognized: jboolean,
}

/// C-ABI `JavaVMAttachArgs` struct passed to `AttachCurrentThread` / `AttachCurrentThreadAsDaemon`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct JavaVmAttachArgs {
    /// Requested JNI version (must be at least `JNI_VERSION_1_2`).
    pub version: jint,
    /// Optional MUTF-8 thread name.
    pub name: *mut c_char,
    /// Optional global reference to a `java.lang.ThreadGroup`.
    pub group: jobject,
}

/// C-ABI `JNIInvokeInterface_` function table matching `jni.h`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct JniInvokeInterface {
    /// Reserved slot 0.
    pub reserved0: *mut c_void,
    /// Reserved slot 1.
    pub reserved1: *mut c_void,
    /// Reserved slot 2.
    pub reserved2: *mut c_void,
    /// `DestroyJavaVM`.
    pub destroy_java_vm: unsafe extern "system" fn(vm: *mut JavaVM) -> jint,
    /// `AttachCurrentThread`.
    pub attach_current_thread: unsafe extern "system" fn(
        vm: *mut JavaVM,
        penv: *mut *mut c_void,
        args: *mut c_void,
    ) -> jint,
    /// `DetachCurrentThread`.
    pub detach_current_thread: unsafe extern "system" fn(vm: *mut JavaVM) -> jint,
    /// `GetEnv`.
    pub get_env:
        unsafe extern "system" fn(vm: *mut JavaVM, penv: *mut *mut c_void, version: jint) -> jint,
    /// `AttachCurrentThreadAsDaemon`.
    pub attach_current_thread_as_daemon: unsafe extern "system" fn(
        vm: *mut JavaVM,
        penv: *mut *mut c_void,
        args: *mut c_void,
    ) -> jint,
}

impl Debug for JniInvokeInterface {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("JniInvokeInterface").finish_non_exhaustive()
    }
}

// SAFETY: `JniInvokeInterface` stores only immutable function pointers and null reserved pointers.
unsafe impl Send for JniInvokeInterface {}
// SAFETY: `JniInvokeInterface` stores only immutable function pointers and null reserved pointers.
unsafe impl Sync for JniInvokeInterface {}

/// Exact 236-slot C-ABI `JNINativeInterface_` function table matching `jni.h` (JNI 1.1..24).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct JniNativeInterface {
    /// Slot 0: reserved0.
    pub reserved0: *mut c_void,
    /// Slot 1: reserved1.
    pub reserved1: *mut c_void,
    /// Slot 2: reserved2.
    pub reserved2: *mut c_void,
    /// Slot 3: reserved3.
    pub reserved3: *mut c_void,
    /// Slot 4: `GetVersion`.
    pub get_version: unsafe extern "system" fn(*mut JNIEnv) -> jint,
    /// Slot 5: `DefineClass`.
    pub define_class: unsafe extern "system" fn(
        *mut JNIEnv,
        *const c_char,
        jobject,
        *const jbyte,
        jsize,
    ) -> jclass,
    /// Slot 6: `FindClass`.
    pub find_class: unsafe extern "system" fn(*mut JNIEnv, *const c_char) -> jclass,
    /// Slot 7: `FromReflectedMethod`.
    pub from_reflected_method: unsafe extern "system" fn(*mut JNIEnv, jobject) -> jmethodID,
    /// Slot 8: `FromReflectedField`.
    pub from_reflected_field: unsafe extern "system" fn(*mut JNIEnv, jobject) -> jfieldID,
    /// Slot 9: `ToReflectedMethod`.
    pub to_reflected_method:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, jboolean) -> jobject,
    /// Slot 10: `GetSuperclass`.
    pub get_superclass: unsafe extern "system" fn(*mut JNIEnv, jclass) -> jclass,
    /// Slot 11: `IsAssignableFrom`.
    pub is_assignable_from: unsafe extern "system" fn(*mut JNIEnv, jclass, jclass) -> jboolean,
    /// Slot 12: `ToReflectedField`.
    pub to_reflected_field:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID, jboolean) -> jobject,
    /// Slot 13: `Throw`.
    pub throw: unsafe extern "system" fn(*mut JNIEnv, jthrowable) -> jint,
    /// Slot 14: `ThrowNew`.
    pub throw_new: unsafe extern "system" fn(*mut JNIEnv, jclass, *const c_char) -> jint,
    /// Slot 15: `ExceptionOccurred`.
    pub exception_occurred: unsafe extern "system" fn(*mut JNIEnv) -> jthrowable,
    /// Slot 16: `ExceptionDescribe`.
    pub exception_describe: unsafe extern "system" fn(*mut JNIEnv),
    /// Slot 17: `ExceptionClear`.
    pub exception_clear: unsafe extern "system" fn(*mut JNIEnv),
    /// Slot 18: `FatalError`.
    pub fatal_error: unsafe extern "system" fn(*mut JNIEnv, *const c_char),
    /// Slot 19: `PushLocalFrame`.
    pub push_local_frame: unsafe extern "system" fn(*mut JNIEnv, jint) -> jint,
    /// Slot 20: `PopLocalFrame`.
    pub pop_local_frame: unsafe extern "system" fn(*mut JNIEnv, jobject) -> jobject,
    /// Slot 21: `NewGlobalRef`.
    pub new_global_ref: unsafe extern "system" fn(*mut JNIEnv, jobject) -> jobject,
    /// Slot 22: `DeleteGlobalRef`.
    pub delete_global_ref: unsafe extern "system" fn(*mut JNIEnv, jobject),
    /// Slot 23: `DeleteLocalRef`.
    pub delete_local_ref: unsafe extern "system" fn(*mut JNIEnv, jobject),
    /// Slot 24: `IsSameObject`.
    pub is_same_object: unsafe extern "system" fn(*mut JNIEnv, jobject, jobject) -> jboolean,
    /// Slot 25: `NewLocalRef`.
    pub new_local_ref: unsafe extern "system" fn(*mut JNIEnv, jobject) -> jobject,
    /// Slot 26: `EnsureLocalCapacity`.
    pub ensure_local_capacity: unsafe extern "system" fn(*mut JNIEnv, jint) -> jint,
    /// Slot 27: `AllocObject`.
    pub alloc_object: unsafe extern "system" fn(*mut JNIEnv, jclass) -> jobject,
    /// Slot 28: `NewObject`.
    pub new_object: unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, ...) -> jobject,
    /// Slot 29: `NewObjectV`.
    pub new_object_v:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, VaList<'_>) -> jobject,
    /// Slot 30: `NewObjectA`.
    pub new_object_a:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, *const JValue) -> jobject,
    /// Slot 31: `GetObjectClass`.
    pub get_object_class: unsafe extern "system" fn(*mut JNIEnv, jobject) -> jclass,
    /// Slot 32: `IsInstanceOf`.
    pub is_instance_of: unsafe extern "system" fn(*mut JNIEnv, jobject, jclass) -> jboolean,
    /// Slot 33: `GetMethodID`.
    pub get_method_id:
        unsafe extern "system" fn(*mut JNIEnv, jclass, *const c_char, *const c_char) -> jmethodID,

    /// Slot 34: `CallObjectMethod`.
    pub call_object_method: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, ...) -> jobject,
    /// Slot 35: `CallObjectMethodV`.
    pub call_object_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, VaList<'_>) -> jobject,
    /// Slot 36: `CallObjectMethodA`.
    pub call_object_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, *const JValue) -> jobject,
    /// Slot 37: `CallBooleanMethod`.
    pub call_boolean_method: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, ...) -> jboolean,
    /// Slot 38: `CallBooleanMethodV`.
    pub call_boolean_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, VaList<'_>) -> jboolean,
    /// Slot 39: `CallBooleanMethodA`.
    pub call_boolean_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, *const JValue) -> jboolean,
    /// Slot 40: `CallByteMethod`.
    pub call_byte_method: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, ...) -> jbyte,
    /// Slot 41: `CallByteMethodV`.
    pub call_byte_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, VaList<'_>) -> jbyte,
    /// Slot 42: `CallByteMethodA`.
    pub call_byte_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, *const JValue) -> jbyte,
    /// Slot 43: `CallCharMethod`.
    pub call_char_method: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, ...) -> jchar,
    /// Slot 44: `CallCharMethodV`.
    pub call_char_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, VaList<'_>) -> jchar,
    /// Slot 45: `CallCharMethodA`.
    pub call_char_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, *const JValue) -> jchar,
    /// Slot 46: `CallShortMethod`.
    pub call_short_method: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, ...) -> jshort,
    /// Slot 47: `CallShortMethodV`.
    pub call_short_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, VaList<'_>) -> jshort,
    /// Slot 48: `CallShortMethodA`.
    pub call_short_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, *const JValue) -> jshort,
    /// Slot 49: `CallIntMethod`.
    pub call_int_method: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, ...) -> jint,
    /// Slot 50: `CallIntMethodV`.
    pub call_int_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, VaList<'_>) -> jint,
    /// Slot 51: `CallIntMethodA`.
    pub call_int_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, *const JValue) -> jint,
    /// Slot 52: `CallLongMethod`.
    pub call_long_method: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, ...) -> jlong,
    /// Slot 53: `CallLongMethodV`.
    pub call_long_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, VaList<'_>) -> jlong,
    /// Slot 54: `CallLongMethodA`.
    pub call_long_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, *const JValue) -> jlong,
    /// Slot 55: `CallFloatMethod`.
    pub call_float_method: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, ...) -> jfloat,
    /// Slot 56: `CallFloatMethodV`.
    pub call_float_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, VaList<'_>) -> jfloat,
    /// Slot 57: `CallFloatMethodA`.
    pub call_float_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, *const JValue) -> jfloat,
    /// Slot 58: `CallDoubleMethod`.
    pub call_double_method: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, ...) -> jdouble,
    /// Slot 59: `CallDoubleMethodV`.
    pub call_double_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, VaList<'_>) -> jdouble,
    /// Slot 60: `CallDoubleMethodA`.
    pub call_double_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, *const JValue) -> jdouble,
    /// Slot 61: `CallVoidMethod`.
    pub call_void_method: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, ...),
    /// Slot 62: `CallVoidMethodV`.
    pub call_void_method_v: unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, VaList<'_>),
    /// Slot 63: `CallVoidMethodA`.
    pub call_void_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jmethodID, *const JValue),

    /// Slot 64: `CallNonvirtualObjectMethod`.
    pub call_nonvirtual_object_method:
        unsafe extern "C" fn(*mut JNIEnv, jobject, jclass, jmethodID, ...) -> jobject,
    /// Slot 65: `CallNonvirtualObjectMethodV`.
    pub call_nonvirtual_object_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, VaList<'_>) -> jobject,
    /// Slot 66: `CallNonvirtualObjectMethodA`.
    pub call_nonvirtual_object_method_a: unsafe extern "system" fn(
        *mut JNIEnv,
        jobject,
        jclass,
        jmethodID,
        *const JValue,
    ) -> jobject,
    /// Slot 67: `CallNonvirtualBooleanMethod`.
    pub call_nonvirtual_boolean_method:
        unsafe extern "C" fn(*mut JNIEnv, jobject, jclass, jmethodID, ...) -> jboolean,
    /// Slot 68: `CallNonvirtualBooleanMethodV`.
    pub call_nonvirtual_boolean_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, VaList<'_>) -> jboolean,
    /// Slot 69: `CallNonvirtualBooleanMethodA`.
    pub call_nonvirtual_boolean_method_a: unsafe extern "system" fn(
        *mut JNIEnv,
        jobject,
        jclass,
        jmethodID,
        *const JValue,
    ) -> jboolean,
    /// Slot 70: `CallNonvirtualByteMethod`.
    pub call_nonvirtual_byte_method:
        unsafe extern "C" fn(*mut JNIEnv, jobject, jclass, jmethodID, ...) -> jbyte,
    /// Slot 71: `CallNonvirtualByteMethodV`.
    pub call_nonvirtual_byte_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, VaList<'_>) -> jbyte,
    /// Slot 72: `CallNonvirtualByteMethodA`.
    pub call_nonvirtual_byte_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, *const JValue) -> jbyte,
    /// Slot 73: `CallNonvirtualCharMethod`.
    pub call_nonvirtual_char_method:
        unsafe extern "C" fn(*mut JNIEnv, jobject, jclass, jmethodID, ...) -> jchar,
    /// Slot 74: `CallNonvirtualCharMethodV`.
    pub call_nonvirtual_char_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, VaList<'_>) -> jchar,
    /// Slot 75: `CallNonvirtualCharMethodA`.
    pub call_nonvirtual_char_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, *const JValue) -> jchar,
    /// Slot 76: `CallNonvirtualShortMethod`.
    pub call_nonvirtual_short_method:
        unsafe extern "C" fn(*mut JNIEnv, jobject, jclass, jmethodID, ...) -> jshort,
    /// Slot 77: `CallNonvirtualShortMethodV`.
    pub call_nonvirtual_short_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, VaList<'_>) -> jshort,
    /// Slot 78: `CallNonvirtualShortMethodA`.
    pub call_nonvirtual_short_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, *const JValue) -> jshort,
    /// Slot 79: `CallNonvirtualIntMethod`.
    pub call_nonvirtual_int_method:
        unsafe extern "C" fn(*mut JNIEnv, jobject, jclass, jmethodID, ...) -> jint,
    /// Slot 80: `CallNonvirtualIntMethodV`.
    pub call_nonvirtual_int_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, VaList<'_>) -> jint,
    /// Slot 81: `CallNonvirtualIntMethodA`.
    pub call_nonvirtual_int_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, *const JValue) -> jint,
    /// Slot 82: `CallNonvirtualLongMethod`.
    pub call_nonvirtual_long_method:
        unsafe extern "C" fn(*mut JNIEnv, jobject, jclass, jmethodID, ...) -> jlong,
    /// Slot 83: `CallNonvirtualLongMethodV`.
    pub call_nonvirtual_long_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, VaList<'_>) -> jlong,
    /// Slot 84: `CallNonvirtualLongMethodA`.
    pub call_nonvirtual_long_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, *const JValue) -> jlong,
    /// Slot 85: `CallNonvirtualFloatMethod`.
    pub call_nonvirtual_float_method:
        unsafe extern "C" fn(*mut JNIEnv, jobject, jclass, jmethodID, ...) -> jfloat,
    /// Slot 86: `CallNonvirtualFloatMethodV`.
    pub call_nonvirtual_float_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, VaList<'_>) -> jfloat,
    /// Slot 87: `CallNonvirtualFloatMethodA`.
    pub call_nonvirtual_float_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, *const JValue) -> jfloat,
    /// Slot 88: `CallNonvirtualDoubleMethod`.
    pub call_nonvirtual_double_method:
        unsafe extern "C" fn(*mut JNIEnv, jobject, jclass, jmethodID, ...) -> jdouble,
    /// Slot 89: `CallNonvirtualDoubleMethodV`.
    pub call_nonvirtual_double_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, VaList<'_>) -> jdouble,
    /// Slot 90: `CallNonvirtualDoubleMethodA`.
    pub call_nonvirtual_double_method_a: unsafe extern "system" fn(
        *mut JNIEnv,
        jobject,
        jclass,
        jmethodID,
        *const JValue,
    ) -> jdouble,
    /// Slot 91: `CallNonvirtualVoidMethod`.
    pub call_nonvirtual_void_method:
        unsafe extern "C" fn(*mut JNIEnv, jobject, jclass, jmethodID, ...),
    /// Slot 92: `CallNonvirtualVoidMethodV`.
    pub call_nonvirtual_void_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, VaList<'_>),
    /// Slot 93: `CallNonvirtualVoidMethodA`.
    pub call_nonvirtual_void_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jobject, jclass, jmethodID, *const JValue),

    /// Slot 94: `GetFieldID`.
    pub get_field_id:
        unsafe extern "system" fn(*mut JNIEnv, jclass, *const c_char, *const c_char) -> jfieldID,
    /// Slot 95: `GetObjectField`.
    pub get_object_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID) -> jobject,
    /// Slot 96: `GetBooleanField`.
    pub get_boolean_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID) -> jboolean,
    /// Slot 97: `GetByteField`.
    pub get_byte_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID) -> jbyte,
    /// Slot 98: `GetCharField`.
    pub get_char_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID) -> jchar,
    /// Slot 99: `GetShortField`.
    pub get_short_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID) -> jshort,
    /// Slot 100: `GetIntField`.
    pub get_int_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID) -> jint,
    /// Slot 101: `GetLongField`.
    pub get_long_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID) -> jlong,
    /// Slot 102: `GetFloatField`.
    pub get_float_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID) -> jfloat,
    /// Slot 103: `GetDoubleField`.
    pub get_double_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID) -> jdouble,

    /// Slot 104: `SetObjectField`.
    pub set_object_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID, jobject),
    /// Slot 105: `SetBooleanField`.
    pub set_boolean_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID, jboolean),
    /// Slot 106: `SetByteField`.
    pub set_byte_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID, jbyte),
    /// Slot 107: `SetCharField`.
    pub set_char_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID, jchar),
    /// Slot 108: `SetShortField`.
    pub set_short_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID, jshort),
    /// Slot 109: `SetIntField`.
    pub set_int_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID, jint),
    /// Slot 110: `SetLongField`.
    pub set_long_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID, jlong),
    /// Slot 111: `SetFloatField`.
    pub set_float_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID, jfloat),
    /// Slot 112: `SetDoubleField`.
    pub set_double_field: unsafe extern "system" fn(*mut JNIEnv, jobject, jfieldID, jdouble),

    /// Slot 113: `GetStaticMethodID`.
    pub get_static_method_id:
        unsafe extern "system" fn(*mut JNIEnv, jclass, *const c_char, *const c_char) -> jmethodID,

    /// Slot 114: `CallStaticObjectMethod`.
    pub call_static_object_method:
        unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, ...) -> jobject,
    /// Slot 115: `CallStaticObjectMethodV`.
    pub call_static_object_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, VaList<'_>) -> jobject,
    /// Slot 116: `CallStaticObjectMethodA`.
    pub call_static_object_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, *const JValue) -> jobject,
    /// Slot 117: `CallStaticBooleanMethod`.
    pub call_static_boolean_method:
        unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, ...) -> jboolean,
    /// Slot 118: `CallStaticBooleanMethodV`.
    pub call_static_boolean_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, VaList<'_>) -> jboolean,
    /// Slot 119: `CallStaticBooleanMethodA`.
    pub call_static_boolean_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, *const JValue) -> jboolean,
    /// Slot 120: `CallStaticByteMethod`.
    pub call_static_byte_method: unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, ...) -> jbyte,
    /// Slot 121: `CallStaticByteMethodV`.
    pub call_static_byte_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, VaList<'_>) -> jbyte,
    /// Slot 122: `CallStaticByteMethodA`.
    pub call_static_byte_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, *const JValue) -> jbyte,
    /// Slot 123: `CallStaticCharMethod`.
    pub call_static_char_method: unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, ...) -> jchar,
    /// Slot 124: `CallStaticCharMethodV`.
    pub call_static_char_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, VaList<'_>) -> jchar,
    /// Slot 125: `CallStaticCharMethodA`.
    pub call_static_char_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, *const JValue) -> jchar,
    /// Slot 126: `CallStaticShortMethod`.
    pub call_static_short_method:
        unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, ...) -> jshort,
    /// Slot 127: `CallStaticShortMethodV`.
    pub call_static_short_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, VaList<'_>) -> jshort,
    /// Slot 128: `CallStaticShortMethodA`.
    pub call_static_short_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, *const JValue) -> jshort,
    /// Slot 129: `CallStaticIntMethod`.
    pub call_static_int_method: unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, ...) -> jint,
    /// Slot 130: `CallStaticIntMethodV`.
    pub call_static_int_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, VaList<'_>) -> jint,
    /// Slot 131: `CallStaticIntMethodA`.
    pub call_static_int_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, *const JValue) -> jint,
    /// Slot 132: `CallStaticLongMethod`.
    pub call_static_long_method: unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, ...) -> jlong,
    /// Slot 133: `CallStaticLongMethodV`.
    pub call_static_long_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, VaList<'_>) -> jlong,
    /// Slot 134: `CallStaticLongMethodA`.
    pub call_static_long_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, *const JValue) -> jlong,
    /// Slot 135: `CallStaticFloatMethod`.
    pub call_static_float_method:
        unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, ...) -> jfloat,
    /// Slot 136: `CallStaticFloatMethodV`.
    pub call_static_float_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, VaList<'_>) -> jfloat,
    /// Slot 137: `CallStaticFloatMethodA`.
    pub call_static_float_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, *const JValue) -> jfloat,
    /// Slot 138: `CallStaticDoubleMethod`.
    pub call_static_double_method:
        unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, ...) -> jdouble,
    /// Slot 139: `CallStaticDoubleMethodV`.
    pub call_static_double_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, VaList<'_>) -> jdouble,
    /// Slot 140: `CallStaticDoubleMethodA`.
    pub call_static_double_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, *const JValue) -> jdouble,
    /// Slot 141: `CallStaticVoidMethod`.
    pub call_static_void_method: unsafe extern "C" fn(*mut JNIEnv, jclass, jmethodID, ...),
    /// Slot 142: `CallStaticVoidMethodV`.
    pub call_static_void_method_v:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, VaList<'_>),
    /// Slot 143: `CallStaticVoidMethodA`.
    pub call_static_void_method_a:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jmethodID, *const JValue),

    /// Slot 144: `GetStaticFieldID`.
    pub get_static_field_id:
        unsafe extern "system" fn(*mut JNIEnv, jclass, *const c_char, *const c_char) -> jfieldID,
    /// Slot 145: `GetStaticObjectField`.
    pub get_static_object_field:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID) -> jobject,
    /// Slot 146: `GetStaticBooleanField`.
    pub get_static_boolean_field:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID) -> jboolean,
    /// Slot 147: `GetStaticByteField`.
    pub get_static_byte_field: unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID) -> jbyte,
    /// Slot 148: `GetStaticCharField`.
    pub get_static_char_field: unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID) -> jchar,
    /// Slot 149: `GetStaticShortField`.
    pub get_static_short_field: unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID) -> jshort,
    /// Slot 150: `GetStaticIntField`.
    pub get_static_int_field: unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID) -> jint,
    /// Slot 151: `GetStaticLongField`.
    pub get_static_long_field: unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID) -> jlong,
    /// Slot 152: `GetStaticFloatField`.
    pub get_static_float_field: unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID) -> jfloat,
    /// Slot 153: `GetStaticDoubleField`.
    pub get_static_double_field:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID) -> jdouble,

    /// Slot 154: `SetStaticObjectField`.
    pub set_static_object_field: unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID, jobject),
    /// Slot 155: `SetStaticBooleanField`.
    pub set_static_boolean_field:
        unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID, jboolean),
    /// Slot 156: `SetStaticByteField`.
    pub set_static_byte_field: unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID, jbyte),
    /// Slot 157: `SetStaticCharField`.
    pub set_static_char_field: unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID, jchar),
    /// Slot 158: `SetStaticShortField`.
    pub set_static_short_field: unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID, jshort),
    /// Slot 159: `SetStaticIntField`.
    pub set_static_int_field: unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID, jint),
    /// Slot 160: `SetStaticLongField`.
    pub set_static_long_field: unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID, jlong),
    /// Slot 161: `SetStaticFloatField`.
    pub set_static_float_field: unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID, jfloat),
    /// Slot 162: `SetStaticDoubleField`.
    pub set_static_double_field: unsafe extern "system" fn(*mut JNIEnv, jclass, jfieldID, jdouble),

    /// Slot 163: `NewString`.
    pub new_string: unsafe extern "system" fn(*mut JNIEnv, *const jchar, jsize) -> jstring,
    /// Slot 164: `GetStringLength`.
    pub get_string_length: unsafe extern "system" fn(*mut JNIEnv, jstring) -> jsize,
    /// Slot 165: `GetStringChars`.
    pub get_string_chars:
        unsafe extern "system" fn(*mut JNIEnv, jstring, *mut jboolean) -> *const jchar,
    /// Slot 166: `ReleaseStringChars`.
    pub release_string_chars: unsafe extern "system" fn(*mut JNIEnv, jstring, *const jchar),
    /// Slot 167: `NewStringUTF`.
    pub new_string_utf: unsafe extern "system" fn(*mut JNIEnv, *const c_char) -> jstring,
    /// Slot 168: `GetStringUTFLength`.
    pub get_string_utf_length: unsafe extern "system" fn(*mut JNIEnv, jstring) -> jsize,
    /// Slot 169: `GetStringUTFChars`.
    pub get_string_utf_chars:
        unsafe extern "system" fn(*mut JNIEnv, jstring, *mut jboolean) -> *const c_char,
    /// Slot 170: `ReleaseStringUTFChars`.
    pub release_string_utf_chars: unsafe extern "system" fn(*mut JNIEnv, jstring, *const c_char),

    /// Slot 171: `GetArrayLength`.
    pub get_array_length: unsafe extern "system" fn(*mut JNIEnv, jarray) -> jsize,
    /// Slot 172: `NewObjectArray`.
    pub new_object_array:
        unsafe extern "system" fn(*mut JNIEnv, jsize, jclass, jobject) -> jobjectArray,
    /// Slot 173: `GetObjectArrayElement`.
    pub get_object_array_element:
        unsafe extern "system" fn(*mut JNIEnv, jobjectArray, jsize) -> jobject,
    /// Slot 174: `SetObjectArrayElement`.
    pub set_object_array_element:
        unsafe extern "system" fn(*mut JNIEnv, jobjectArray, jsize, jobject),

    /// Slot 175: `NewBooleanArray`.
    pub new_boolean_array: unsafe extern "system" fn(*mut JNIEnv, jsize) -> jbooleanArray,
    /// Slot 176: `NewByteArray`.
    pub new_byte_array: unsafe extern "system" fn(*mut JNIEnv, jsize) -> jbyteArray,
    /// Slot 177: `NewCharArray`.
    pub new_char_array: unsafe extern "system" fn(*mut JNIEnv, jsize) -> jcharArray,
    /// Slot 178: `NewShortArray`.
    pub new_short_array: unsafe extern "system" fn(*mut JNIEnv, jsize) -> jshortArray,
    /// Slot 179: `NewIntArray`.
    pub new_int_array: unsafe extern "system" fn(*mut JNIEnv, jsize) -> jintArray,
    /// Slot 180: `NewLongArray`.
    pub new_long_array: unsafe extern "system" fn(*mut JNIEnv, jsize) -> jlongArray,
    /// Slot 181: `NewFloatArray`.
    pub new_float_array: unsafe extern "system" fn(*mut JNIEnv, jsize) -> jfloatArray,
    /// Slot 182: `NewDoubleArray`.
    pub new_double_array: unsafe extern "system" fn(*mut JNIEnv, jsize) -> jdoubleArray,

    /// Slot 183: `GetBooleanArrayElements`.
    pub get_boolean_array_elements:
        unsafe extern "system" fn(*mut JNIEnv, jbooleanArray, *mut jboolean) -> *mut jboolean,
    /// Slot 184: `GetByteArrayElements`.
    pub get_byte_array_elements:
        unsafe extern "system" fn(*mut JNIEnv, jbyteArray, *mut jboolean) -> *mut jbyte,
    /// Slot 185: `GetCharArrayElements`.
    pub get_char_array_elements:
        unsafe extern "system" fn(*mut JNIEnv, jcharArray, *mut jboolean) -> *mut jchar,
    /// Slot 186: `GetShortArrayElements`.
    pub get_short_array_elements:
        unsafe extern "system" fn(*mut JNIEnv, jshortArray, *mut jboolean) -> *mut jshort,
    /// Slot 187: `GetIntArrayElements`.
    pub get_int_array_elements:
        unsafe extern "system" fn(*mut JNIEnv, jintArray, *mut jboolean) -> *mut jint,
    /// Slot 188: `GetLongArrayElements`.
    pub get_long_array_elements:
        unsafe extern "system" fn(*mut JNIEnv, jlongArray, *mut jboolean) -> *mut jlong,
    /// Slot 189: `GetFloatArrayElements`.
    pub get_float_array_elements:
        unsafe extern "system" fn(*mut JNIEnv, jfloatArray, *mut jboolean) -> *mut jfloat,
    /// Slot 190: `GetDoubleArrayElements`.
    pub get_double_array_elements:
        unsafe extern "system" fn(*mut JNIEnv, jdoubleArray, *mut jboolean) -> *mut jdouble,

    /// Slot 191: `ReleaseBooleanArrayElements`.
    pub release_boolean_array_elements:
        unsafe extern "system" fn(*mut JNIEnv, jbooleanArray, *mut jboolean, jint),
    /// Slot 192: `ReleaseByteArrayElements`.
    pub release_byte_array_elements:
        unsafe extern "system" fn(*mut JNIEnv, jbyteArray, *mut jbyte, jint),
    /// Slot 193: `ReleaseCharArrayElements`.
    pub release_char_array_elements:
        unsafe extern "system" fn(*mut JNIEnv, jcharArray, *mut jchar, jint),
    /// Slot 194: `ReleaseShortArrayElements`.
    pub release_short_array_elements:
        unsafe extern "system" fn(*mut JNIEnv, jshortArray, *mut jshort, jint),
    /// Slot 195: `ReleaseIntArrayElements`.
    pub release_int_array_elements:
        unsafe extern "system" fn(*mut JNIEnv, jintArray, *mut jint, jint),
    /// Slot 196: `ReleaseLongArrayElements`.
    pub release_long_array_elements:
        unsafe extern "system" fn(*mut JNIEnv, jlongArray, *mut jlong, jint),
    /// Slot 197: `ReleaseFloatArrayElements`.
    pub release_float_array_elements:
        unsafe extern "system" fn(*mut JNIEnv, jfloatArray, *mut jfloat, jint),
    /// Slot 198: `ReleaseDoubleArrayElements`.
    pub release_double_array_elements:
        unsafe extern "system" fn(*mut JNIEnv, jdoubleArray, *mut jdouble, jint),

    /// Slot 199: `GetBooleanArrayRegion`.
    pub get_boolean_array_region:
        unsafe extern "system" fn(*mut JNIEnv, jbooleanArray, jsize, jsize, *mut jboolean),
    /// Slot 200: `GetByteArrayRegion`.
    pub get_byte_array_region:
        unsafe extern "system" fn(*mut JNIEnv, jbyteArray, jsize, jsize, *mut jbyte),
    /// Slot 201: `GetCharArrayRegion`.
    pub get_char_array_region:
        unsafe extern "system" fn(*mut JNIEnv, jcharArray, jsize, jsize, *mut jchar),
    /// Slot 202: `GetShortArrayRegion`.
    pub get_short_array_region:
        unsafe extern "system" fn(*mut JNIEnv, jshortArray, jsize, jsize, *mut jshort),
    /// Slot 203: `GetIntArrayRegion`.
    pub get_int_array_region:
        unsafe extern "system" fn(*mut JNIEnv, jintArray, jsize, jsize, *mut jint),
    /// Slot 204: `GetLongArrayRegion`.
    pub get_long_array_region:
        unsafe extern "system" fn(*mut JNIEnv, jlongArray, jsize, jsize, *mut jlong),
    /// Slot 205: `GetFloatArrayRegion`.
    pub get_float_array_region:
        unsafe extern "system" fn(*mut JNIEnv, jfloatArray, jsize, jsize, *mut jfloat),
    /// Slot 206: `GetDoubleArrayRegion`.
    pub get_double_array_region:
        unsafe extern "system" fn(*mut JNIEnv, jdoubleArray, jsize, jsize, *mut jdouble),

    /// Slot 207: `SetBooleanArrayRegion`.
    pub set_boolean_array_region:
        unsafe extern "system" fn(*mut JNIEnv, jbooleanArray, jsize, jsize, *const jboolean),
    /// Slot 208: `SetByteArrayRegion`.
    pub set_byte_array_region:
        unsafe extern "system" fn(*mut JNIEnv, jbyteArray, jsize, jsize, *const jbyte),
    /// Slot 209: `SetCharArrayRegion`.
    pub set_char_array_region:
        unsafe extern "system" fn(*mut JNIEnv, jcharArray, jsize, jsize, *const jchar),
    /// Slot 210: `SetShortArrayRegion`.
    pub set_short_array_region:
        unsafe extern "system" fn(*mut JNIEnv, jshortArray, jsize, jsize, *const jshort),
    /// Slot 211: `SetIntArrayRegion`.
    pub set_int_array_region:
        unsafe extern "system" fn(*mut JNIEnv, jintArray, jsize, jsize, *const jint),
    /// Slot 212: `SetLongArrayRegion`.
    pub set_long_array_region:
        unsafe extern "system" fn(*mut JNIEnv, jlongArray, jsize, jsize, *const jlong),
    /// Slot 213: `SetFloatArrayRegion`.
    pub set_float_array_region:
        unsafe extern "system" fn(*mut JNIEnv, jfloatArray, jsize, jsize, *const jfloat),
    /// Slot 214: `SetDoubleArrayRegion`.
    pub set_double_array_region:
        unsafe extern "system" fn(*mut JNIEnv, jdoubleArray, jsize, jsize, *const jdouble),

    /// Slot 215: `RegisterNatives`.
    pub register_natives:
        unsafe extern "system" fn(*mut JNIEnv, jclass, *const JniNativeMethod, jint) -> jint,
    /// Slot 216: `UnregisterNatives`.
    pub unregister_natives: unsafe extern "system" fn(*mut JNIEnv, jclass) -> jint,
    /// Slot 217: `MonitorEnter`.
    pub monitor_enter: unsafe extern "system" fn(*mut JNIEnv, jobject) -> jint,
    /// Slot 218: `MonitorExit`.
    pub monitor_exit: unsafe extern "system" fn(*mut JNIEnv, jobject) -> jint,
    /// Slot 219: `GetJavaVM`.
    pub get_java_vm: unsafe extern "system" fn(*mut JNIEnv, *mut *mut JavaVM) -> jint,
    /// Slot 220: `GetStringRegion`.
    pub get_string_region:
        unsafe extern "system" fn(*mut JNIEnv, jstring, jsize, jsize, *mut jchar),
    /// Slot 221: `GetStringUTFRegion`.
    pub get_string_utf_region:
        unsafe extern "system" fn(*mut JNIEnv, jstring, jsize, jsize, *mut c_char),
    /// Slot 222: `GetPrimitiveArrayCritical`.
    pub get_primitive_array_critical:
        unsafe extern "system" fn(*mut JNIEnv, jarray, *mut jboolean) -> *mut c_void,
    /// Slot 223: `ReleasePrimitiveArrayCritical`.
    pub release_primitive_array_critical:
        unsafe extern "system" fn(*mut JNIEnv, jarray, *mut c_void, jint),
    /// Slot 224: `GetStringCritical`.
    pub get_string_critical:
        unsafe extern "system" fn(*mut JNIEnv, jstring, *mut jboolean) -> *const jchar,
    /// Slot 225: `ReleaseStringCritical`.
    pub release_string_critical: unsafe extern "system" fn(*mut JNIEnv, jstring, *const jchar),
    /// Slot 226: `NewWeakGlobalRef`.
    pub new_weak_global_ref: unsafe extern "system" fn(*mut JNIEnv, jobject) -> jweak,
    /// Slot 227: `DeleteWeakGlobalRef`.
    pub delete_weak_global_ref: unsafe extern "system" fn(*mut JNIEnv, jweak),
    /// Slot 228: `ExceptionCheck`.
    pub exception_check: unsafe extern "system" fn(*mut JNIEnv) -> jboolean,
    /// Slot 229: `NewDirectByteBuffer`.
    pub new_direct_byte_buffer:
        unsafe extern "system" fn(*mut JNIEnv, *mut c_void, jlong) -> jobject,
    /// Slot 230: `GetDirectBufferAddress`.
    pub get_direct_buffer_address: unsafe extern "system" fn(*mut JNIEnv, jobject) -> *mut c_void,
    /// Slot 231: `GetDirectBufferCapacity`.
    pub get_direct_buffer_capacity: unsafe extern "system" fn(*mut JNIEnv, jobject) -> jlong,
    /// Slot 232: `GetObjectRefType` (JNI 1.6).
    pub get_object_ref_type: unsafe extern "system" fn(*mut JNIEnv, jobject) -> JObjectRefType,
    /// Slot 233: `GetModule` (JNI 9).
    pub get_module: unsafe extern "system" fn(*mut JNIEnv, jclass) -> jobject,
    /// Slot 234: `IsVirtualThread` (JNI 21).
    pub is_virtual_thread: unsafe extern "system" fn(*mut JNIEnv, jobject) -> jboolean,
    /// Slot 235: `GetStringUTFLengthAsLong` (JNI 24).
    pub get_string_utf_length_as_long: unsafe extern "system" fn(*mut JNIEnv, jstring) -> jlong,
}

impl Debug for JniNativeInterface {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("JniNativeInterface").finish_non_exhaustive()
    }
}

// SAFETY: `JniNativeInterface` stores only immutable function pointers and null reserved pointers.
unsafe impl Send for JniNativeInterface {}
// SAFETY: `JniNativeInterface` stores only immutable function pointers and null reserved pointers.
unsafe impl Sync for JniNativeInterface {}

/// Compile-time ABI layout verification against `OpenJDK` `jni.h` slot offsets.
const _: () = {
    const PTR: usize = size_of::<*const c_void>();
    assert!(size_of::<JniInvokeInterface>() == 8 * PTR);
    assert!(std::mem::offset_of!(JniInvokeInterface, destroy_java_vm) == 3 * PTR);
    assert!(std::mem::offset_of!(JniInvokeInterface, attach_current_thread) == 4 * PTR);
    assert!(std::mem::offset_of!(JniInvokeInterface, detach_current_thread) == 5 * PTR);
    assert!(std::mem::offset_of!(JniInvokeInterface, get_env) == 6 * PTR);
    assert!(std::mem::offset_of!(JniInvokeInterface, attach_current_thread_as_daemon) == 7 * PTR);

    assert!(size_of::<JniNativeInterface>() == 236 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, get_version) == 4 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, push_local_frame) == 19 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, get_method_id) == 33 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, call_int_method_v) == 50 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, call_nonvirtual_object_method) == 64 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, get_field_id) == 94 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, get_int_field) == 100 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, get_static_method_id) == 113 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, get_static_field_id) == 144 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, get_static_int_field) == 150 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, new_string) == 163 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, get_array_length) == 171 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, new_boolean_array) == 175 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, get_byte_array_region) == 200 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, register_natives) == 215 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, exception_check) == 228 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, new_direct_byte_buffer) == 229 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, get_object_ref_type) == 232 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, get_module) == 233 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, is_virtual_thread) == 234 * PTR);
    assert!(std::mem::offset_of!(JniNativeInterface, get_string_utf_length_as_long) == 235 * PTR);
};

/// `c_int` alias re-export for variadic argument unpacking.
pub(crate) type JniCInt = c_int;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jni::env::JNI_NATIVE_INTERFACE;
    use crate::jni::invocation::JNI_INVOKE_INTERFACE;

    #[test]
    fn debug_formats_jni_abi_types() {
        let val = JValue { j: 42 };
        assert!(format!("{val:?}").contains("JValue"));
        assert!(format!("{JNI_INVOKE_INTERFACE:?}").contains("JniInvokeInterface"));
        assert!(format!("{JNI_NATIVE_INTERFACE:?}").contains("JniNativeInterface"));
    }
}
