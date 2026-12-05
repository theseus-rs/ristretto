import java.lang.foreign.*;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.VarHandle;
import java.nio.ByteOrder;
import java.nio.file.Path;

public class Test {
    public static void main(String[] args) throws Throwable {
        Linker linker = Linker.nativeLinker();
        SymbolLookup stdlib = linker.defaultLookup();

        // 1. Primitive integer and pointer downcalls (strlen, abs, memcmp)
        MethodHandle strlen = linker.downcallHandle(
            stdlib.find("strlen").orElseThrow(),
            FunctionDescriptor.of(ValueLayout.JAVA_LONG, ValueLayout.ADDRESS)
        );
        MethodHandle abs = linker.downcallHandle(
            stdlib.find("abs").orElseThrow(),
            FunctionDescriptor.of(ValueLayout.JAVA_INT, ValueLayout.JAVA_INT)
        );
        MethodHandle memcmp = linker.downcallHandle(
            stdlib.find("memcmp").orElseThrow(),
            FunctionDescriptor.of(
                ValueLayout.JAVA_INT,
                ValueLayout.ADDRESS,
                ValueLayout.ADDRESS,
                ValueLayout.JAVA_LONG
            )
        );

        try (Arena arena = Arena.ofConfined()) {
            MemorySegment hello = arena.allocateFrom("Hello, FFM World!");
            long len = (long) strlen.invokeExact(hello);
            System.out.println("strlen=" + len);
            System.out.println("abs=" + (int) abs.invokeExact(-12345));

            MemorySegment s1 = arena.allocateFrom("abcdef");
            MemorySegment s2 = arena.allocateFrom("abcdef");
            MemorySegment s3 = arena.allocateFrom("abcdeg");
            System.out.println("memcmp_eq=" + (int) memcmp.invokeExact(s1, s2, 6L));
            System.out.println("memcmp_lt=" + ((int) memcmp.invokeExact(s1, s3, 6L) < 0));
        }

        // 2. Floating-point downcalls (sin, cos, pow, sqrt)
        MethodHandle sin = linker.downcallHandle(
            stdlib.find("sin").orElseThrow(),
            FunctionDescriptor.of(ValueLayout.JAVA_DOUBLE, ValueLayout.JAVA_DOUBLE)
        );
        MethodHandle pow = linker.downcallHandle(
            stdlib.find("pow").orElseThrow(),
            FunctionDescriptor.of(
                ValueLayout.JAVA_DOUBLE,
                ValueLayout.JAVA_DOUBLE,
                ValueLayout.JAVA_DOUBLE
            )
        );
        MethodHandle sqrt = linker.downcallHandle(
            stdlib.find("sqrt").orElseThrow(),
            FunctionDescriptor.of(ValueLayout.JAVA_DOUBLE, ValueLayout.JAVA_DOUBLE)
        );

        System.out.println("sin0=" + ((double) sin.invokeExact(0.0) == 0.0));
        System.out.println("pow=" + (long) Math.round((double) pow.invokeExact(2.0, 10.0)));
        System.out.println("sqrt=" + (long) Math.round((double) sqrt.invokeExact(144.0)));

        // 3. Variadic downcall with >8 arguments spilling to the stack (snprintf)
        MethodHandle snprintf = linker.downcallHandle(
            stdlib.find("snprintf").orElseThrow(),
            FunctionDescriptor.of(
                ValueLayout.JAVA_INT,
                ValueLayout.ADDRESS,
                ValueLayout.JAVA_LONG,
                ValueLayout.ADDRESS,
                ValueLayout.JAVA_INT,
                ValueLayout.JAVA_LONG,
                ValueLayout.JAVA_DOUBLE,
                ValueLayout.ADDRESS,
                ValueLayout.JAVA_INT,
                ValueLayout.JAVA_INT,
                ValueLayout.JAVA_INT,
                ValueLayout.JAVA_INT,
                ValueLayout.JAVA_INT,
                ValueLayout.JAVA_INT
            ),
            Linker.Option.firstVariadicArg(3)
        );

        try (Arena arena = Arena.ofConfined()) {
            MemorySegment buf = arena.allocate(256);
            MemorySegment fmt = arena.allocateFrom("%d:%lld:%.2f:%s:%d,%d,%d,%d,%d,%d");
            MemorySegment tag = arena.allocateFrom("ok");
            int written = (int) snprintf.invokeExact(
                buf, 256L, fmt,
                42, 9876543210L, 3.25, tag,
                1, 2, 3, 4, 5, 6
            );
            System.out.println("snprintf_len=" + written);
            System.out.println("snprintf=" + buf.getString(0));
        }

        // 4. C malloc/free foreign pointer dereference, copySwapMemory0, and atomic CAS
        MethodHandle malloc = linker.downcallHandle(
            stdlib.find("malloc").orElseThrow(),
            FunctionDescriptor.of(ValueLayout.ADDRESS, ValueLayout.JAVA_LONG)
        );
        MethodHandle free = linker.downcallHandle(
            stdlib.find("free").orElseThrow(),
            FunctionDescriptor.ofVoid(ValueLayout.ADDRESS)
        );

        MemorySegment raw = (MemorySegment) malloc.invokeExact(64L);
        try {
            MemorySegment foreign = raw.reinterpret(64L);
            foreign.set(ValueLayout.JAVA_INT, 0, 0x11223344);
            foreign.set(ValueLayout.JAVA_LONG, 8, 0x0102030405060708L);
            foreign.setString(16, "foreign-mem");

            System.out.println("foreign_int=" + Integer.toHexString(foreign.get(ValueLayout.JAVA_INT, 0)));
            System.out.println("foreign_long=" + Long.toHexString(foreign.get(ValueLayout.JAVA_LONG, 8)));
            System.out.println("foreign_strlen=" + (long) strlen.invokeExact(foreign.asSlice(16)));

            // Byte-swapped copy (Unsafe.copySwapMemory0 with null native base)
            ByteOrder swappedOrder = ByteOrder.nativeOrder() == ByteOrder.LITTLE_ENDIAN
                ? ByteOrder.BIG_ENDIAN
                : ByteOrder.LITTLE_ENDIAN;
            int[] dstInts = new int[1];
            MemorySegment.copy(
                foreign, ValueLayout.JAVA_INT_UNALIGNED.withOrder(swappedOrder), 0,
                dstInts, 0, 1
            );
            System.out.println("swapped_int=" + Integer.toHexString(dstInts[0]));

            // Atomic CAS on foreign C-allocated memory
            VarHandle vhInt = ValueLayout.JAVA_INT.varHandle();
            boolean casOk = vhInt.compareAndSet(foreign, 0L, 0x11223344, 0x55667788);
            System.out.println("foreign_cas=" + casOk + ":" + Integer.toHexString(foreign.get(ValueLayout.JAVA_INT, 0)));
        } finally {
            free.invokeExact(raw);
        }

        // 5. Multi-arena independent SymbolLookup.libraryLookup lifecycles
        String bootLibPath = System.getProperty("sun.boot.library.path");
        Path libraryPath = System.getProperty("os.name").startsWith("Windows")
            ? Path.of(System.getenv("SystemRoot"), "System32", "ucrtbase.dll")
            : Path.of(bootLibPath, System.mapLibraryName("syslookup"));
        Arena arena1 = Arena.ofConfined();
        Arena arena2 = Arena.ofConfined();
        try {
            SymbolLookup lib1 = SymbolLookup.libraryLookup(libraryPath, arena1);
            SymbolLookup lib2 = SymbolLookup.libraryLookup(libraryPath, arena2);
            MemorySegment sym1 = lib1.find("strlen").orElseThrow();
            MemorySegment sym2 = lib2.find("strlen").orElseThrow();
            System.out.println("liblookup_found=" + (sym1.address() != 0 && sym2.address() != 0));
            arena1.close();

            // Arena 2 must still work after Arena 1 unloads its raw native library handle.
            MethodHandle strlen2 = linker.downcallHandle(
                sym2,
                FunctionDescriptor.of(ValueLayout.JAVA_LONG, ValueLayout.ADDRESS)
            );
            MemorySegment probe = arena2.allocateFrom("still-alive");
            System.out.println("arena2_after_arena1_close=" + (long) strlen2.invokeExact(probe));
        } finally {
            if (arena1.scope().isAlive()) {
                arena1.close();
            }
            arena2.close();
        }
    }
}
