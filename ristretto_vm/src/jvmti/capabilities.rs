//! JVMTI capabilities bitset matching the standard `jvmtiCapabilities` layout.

use bitflags::bitflags;

bitflags! {
    /// Bitset of JVMTI capabilities matching the exact bit order of the C `jvmtiCapabilities`
    /// structure.
    #[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
    pub struct JvmtiCapabilities: u128 {
        /// Can set and get object tags (`can_tag_objects`).
        const CAN_TAG_OBJECTS = 1 << 0;
        /// Can set field modification watchpoints (`can_generate_field_modification_events`).
        const CAN_GENERATE_FIELD_MODIFICATION_EVENTS = 1 << 1;
        /// Can set field access watchpoints (`can_generate_field_access_events`).
        const CAN_GENERATE_FIELD_ACCESS_EVENTS = 1 << 2;
        /// Can retrieve method bytecodes (`can_get_bytecodes`).
        const CAN_GET_BYTECODES = 1 << 3;
        /// Can query whether a field or method is synthetic (`can_get_synthetic_attribute`).
        const CAN_GET_SYNTHETIC_ATTRIBUTE = 1 << 4;
        /// Can query monitors owned by a thread (`can_get_owned_monitor_info`).
        const CAN_GET_OWNED_MONITOR_INFO = 1 << 5;
        /// Can query the monitor a thread is waiting to enter (`can_get_current_contended_monitor`).
        const CAN_GET_CURRENT_CONTENDED_MONITOR = 1 << 6;
        /// Can query object monitor usage (`can_get_monitor_info`).
        const CAN_GET_MONITOR_INFO = 1 << 7;
        /// Can pop frames from a suspended thread (`can_pop_frame`).
        const CAN_POP_FRAME = 1 << 8;
        /// Can redefine loaded classes (`can_redefine_classes`).
        const CAN_REDEFINE_CLASSES = 1 << 9;
        /// Can stop or interrupt threads (`can_signal_thread`).
        const CAN_SIGNAL_THREAD = 1 << 10;
        /// Can query source file names (`can_get_source_file_name`).
        const CAN_GET_SOURCE_FILE_NAME = 1 << 11;
        /// Can query line number tables (`can_get_line_numbers`).
        const CAN_GET_LINE_NUMBERS = 1 << 12;
        /// Can query `SourceDebugExtension` attributes (`can_get_source_debug_extension`).
        const CAN_GET_SOURCE_DEBUG_EXTENSION = 1 << 13;
        /// Can inspect and modify local variables (`can_access_local_variables`).
        const CAN_ACCESS_LOCAL_VARIABLES = 1 << 14;
        /// Can preserve original method declaration order (`can_maintain_original_method_order`).
        const CAN_MAINTAIN_ORIGINAL_METHOD_ORDER = 1 << 15;
        /// Can generate single-step events (`can_generate_single_step_events`).
        const CAN_GENERATE_SINGLE_STEP_EVENTS = 1 << 16;
        /// Can generate exception and exception-catch events (`can_generate_exception_events`).
        const CAN_GENERATE_EXCEPTION_EVENTS = 1 << 17;
        /// Can generate frame-pop events (`can_generate_frame_pop_events`).
        const CAN_GENERATE_FRAME_POP_EVENTS = 1 << 18;
        /// Can set and receive breakpoint events (`can_generate_breakpoint_events`).
        const CAN_GENERATE_BREAKPOINT_EVENTS = 1 << 19;
        /// Can suspend and resume threads (`can_suspend`).
        const CAN_SUSPEND = 1 << 20;
        /// Can redefine any modifiable class (`can_redefine_any_class`).
        const CAN_REDEFINE_ANY_CLASS = 1 << 21;
        /// Can query CPU time of the current thread (`can_get_current_thread_cpu_time`).
        const CAN_GET_CURRENT_THREAD_CPU_TIME = 1 << 22;
        /// Can query CPU time of any thread (`can_get_thread_cpu_time`).
        const CAN_GET_THREAD_CPU_TIME = 1 << 23;
        /// Can generate method entry events (`can_generate_method_entry_events`).
        const CAN_GENERATE_METHOD_ENTRY_EVENTS = 1 << 24;
        /// Can generate method exit events (`can_generate_method_exit_events`).
        const CAN_GENERATE_METHOD_EXIT_EVENTS = 1 << 25;
        /// Can generate `ClassFileLoadHook` for all classes (`can_generate_all_class_hook_events`).
        const CAN_GENERATE_ALL_CLASS_HOOK_EVENTS = 1 << 26;
        /// Can generate compiled method load/unload events (`can_generate_compiled_method_load_events`).
        const CAN_GENERATE_COMPILED_METHOD_LOAD_EVENTS = 1 << 27;
        /// Can generate monitor wait/contention events (`can_generate_monitor_events`).
        const CAN_GENERATE_MONITOR_EVENTS = 1 << 28;
        /// Can generate VM object allocation events (`can_generate_vm_object_alloc_events`).
        const CAN_GENERATE_VM_OBJECT_ALLOC_EVENTS = 1 << 29;
        /// Can generate native method bind events (`can_generate_native_method_bind_events`).
        const CAN_GENERATE_NATIVE_METHOD_BIND_EVENTS = 1 << 30;
        /// Can generate garbage collection start/finish events (`can_generate_garbage_collection_events`).
        const CAN_GENERATE_GARBAGE_COLLECTION_EVENTS = 1 << 31;
        /// Can generate object free events (`can_generate_object_free_events`).
        const CAN_GENERATE_OBJECT_FREE_EVENTS = 1 << 32;
        /// Can force early return from a frame (`can_force_early_return`).
        const CAN_FORCE_EARLY_RETURN = 1 << 33;
        /// Can query owned monitors with stack depths (`can_get_owned_monitor_stack_depth_info`).
        const CAN_GET_OWNED_MONITOR_STACK_DEPTH_INFO = 1 << 34;
        /// Can retrieve raw class constant pools (`can_get_constant_pool`).
        const CAN_GET_CONSTANT_POOL = 1 << 35;
        /// Can set native method prefixes (`can_set_native_method_prefix`).
        const CAN_SET_NATIVE_METHOD_PREFIX = 1 << 36;
        /// Can retransform classes (`can_retransform_classes`).
        const CAN_RETRANSFORM_CLASSES = 1 << 37;
        /// Can retransform any modifiable class (`can_retransform_any_class`).
        const CAN_RETRANSFORM_ANY_CLASS = 1 << 38;
        /// Can generate heap exhaustion events (`can_generate_resource_exhaustion_heap_events`).
        const CAN_GENERATE_RESOURCE_EXHAUSTION_HEAP_EVENTS = 1 << 39;
        /// Can generate thread exhaustion events (`can_generate_resource_exhaustion_threads_events`).
        const CAN_GENERATE_RESOURCE_EXHAUSTION_THREADS_EVENTS = 1 << 40;
        /// Can generate early `VMStart` events (`can_generate_early_vmstart`).
        const CAN_GENERATE_EARLY_VMSTART = 1 << 41;
        /// Can generate early `ClassFileLoadHook` events (`can_generate_early_class_hook_events`).
        const CAN_GENERATE_EARLY_CLASS_HOOK_EVENTS = 1 << 42;
        /// Can generate sampled object allocation events (`can_generate_sampled_object_alloc_events`).
        const CAN_GENERATE_SAMPLED_OBJECT_ALLOC_EVENTS = 1 << 43;
        /// Can observe and control virtual threads (`can_support_virtual_threads`).
        const CAN_SUPPORT_VIRTUAL_THREADS = 1 << 44;
    }
}

impl JvmtiCapabilities {
    /// Returns the full set of potential JVMTI capabilities supported by Ristretto VM.
    #[must_use]
    pub const fn potential() -> Self {
        Self::all()
    }

    /// Converts capabilities to the 16-byte little-endian word representation used by C
    /// `jvmtiCapabilities`.
    #[must_use]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "splitting 128-bit mask into four 32-bit words intentionally truncates upper bits"
    )]
    pub const fn to_raw_words(self) -> [u32; 4] {
        let bits = self.bits();
        [
            bits as u32,
            (bits >> 32) as u32,
            (bits >> 64) as u32,
            (bits >> 96) as u32,
        ]
    }

    /// Constructs capabilities from the four 32-bit words of C `jvmtiCapabilities`.
    #[must_use]
    pub const fn from_raw_words(words: [u32; 4]) -> Self {
        let bits = (words[0] as u128)
            | ((words[1] as u128) << 32)
            | ((words[2] as u128) << 64)
            | ((words[3] as u128) << 96);
        Self::from_bits_truncate(bits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_capabilities_roundtrip() {
        let caps = JvmtiCapabilities::CAN_GENERATE_BREAKPOINT_EVENTS
            | JvmtiCapabilities::CAN_GENERATE_SINGLE_STEP_EVENTS
            | JvmtiCapabilities::CAN_ACCESS_LOCAL_VARIABLES
            | JvmtiCapabilities::CAN_SUPPORT_VIRTUAL_THREADS;
        let words = caps.to_raw_words();
        assert_eq!(JvmtiCapabilities::from_raw_words(words), caps);
        assert!(JvmtiCapabilities::potential().contains(caps));
    }
}
