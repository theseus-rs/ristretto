//! Polymorphic signature method table for `MethodHandle` and `VarHandle`.

use ahash::AHashMap;
use std::sync::LazyLock;

/// A list of methods that are designated as polymorphic in the Java Virtual Machine.
///
/// Polymorphic methods can accept different argument types and return types at different call
/// sites, even though they have a single method descriptor in the class file. The JVM uses a
/// special invokedynamic mechanism to dispatch these methods.
///
/// Each entry is a tuple of (`class_name`, `method_name`, `method_descriptor`) that identifies a
/// polymorphic method. `VarHandle` access modes with a fixed result also match the return descriptor.
///
/// These methods are primarily used with method handles and the invokedynamic instruction
/// in Java's reflection and lambda implementations.
///
/// TODO: This implementation should likely be refactored to use a more dynamic approach that looks
///       for the `PolymorphicSignature` annotation in the method attributes, rather than hardcoding
///       the method names and classes.
pub static POLYMORPHIC_METHODS: LazyLock<AHashMap<(&'static str, &'static str), &'static str>> =
    LazyLock::new(|| {
        let mut map = AHashMap::default();
        // MethodHandle polymorphic methods
        map.insert(
            ("java/lang/invoke/MethodHandle", "invoke"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/MethodHandle", "invokeBasic"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/MethodHandle", "invokeExact"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/MethodHandle", "linkToInterface"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/MethodHandle", "linkToNative"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/MethodHandle", "linkToSpecial"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/MethodHandle", "linkToStatic"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/MethodHandle", "linkToVirtual"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        // VarHandle signature-polymorphic methods as defined by JVMS §5.4.3.5.
        // These method names are part of the public java.lang.invoke.VarHandle API
        // and are stable across Java versions.
        map.insert(
            ("java/lang/invoke/VarHandle", "get"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "set"),
            "([Ljava/lang/Object;)V",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getVolatile"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "setVolatile"),
            "([Ljava/lang/Object;)V",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getOpaque"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "setOpaque"),
            "([Ljava/lang/Object;)V",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAcquire"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "setRelease"),
            "([Ljava/lang/Object;)V",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "compareAndSet"),
            "([Ljava/lang/Object;)Z",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "compareAndExchange"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "compareAndExchangeAcquire"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "compareAndExchangeRelease"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "weakCompareAndSetPlain"),
            "([Ljava/lang/Object;)Z",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "weakCompareAndSet"),
            "([Ljava/lang/Object;)Z",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "weakCompareAndSetAcquire"),
            "([Ljava/lang/Object;)Z",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "weakCompareAndSetRelease"),
            "([Ljava/lang/Object;)Z",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndSet"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndSetAcquire"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndSetRelease"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndAdd"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndAddAcquire"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndAddRelease"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseOr"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseOrAcquire"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseOrRelease"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseAnd"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseAndAcquire"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseAndRelease"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseXor"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseXorAcquire"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map.insert(
            ("java/lang/invoke/VarHandle", "getAndBitwiseXorRelease"),
            "([Ljava/lang/Object;)Ljava/lang/Object;",
        );
        map
    });
