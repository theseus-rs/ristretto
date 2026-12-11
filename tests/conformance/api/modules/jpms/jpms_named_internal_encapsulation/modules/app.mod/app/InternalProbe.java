package app;

import jdk.internal.misc.Unsafe;

public final class InternalProbe {
    public static Object callStatic() {
        return Unsafe.getUnsafe();
    }

    public static Class<?> loadClassLiteral() {
        return Unsafe.class;
    }

    public static Object allocateArray() {
        return new Unsafe[1];
    }

    public static Object castObject(Object value) {
        return (Unsafe) value;
    }
}
