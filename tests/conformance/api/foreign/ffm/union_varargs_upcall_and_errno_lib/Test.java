import java.lang.foreign.*;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.lang.invoke.VarHandle;
import java.nio.file.Path;

public class Test {
    static double scoreVec(MemorySegment vecPtr, double bias) {
        MemorySegment v = vecPtr.reinterpret(32);
        long sum = v.get(ValueLayout.JAVA_LONG, 0)
                + v.get(ValueLayout.JAVA_LONG, 8)
                + v.get(ValueLayout.JAVA_LONG, 16)
                + v.get(ValueLayout.JAVA_LONG, 24);
        return sum + bias;
    }

    public static void main(String[] args) throws Throwable {
        String libDir = System.getProperty("java.library.path");
        Path libPath = Path.of(libDir, System.mapLibraryName("ffm25_abi"));
        Linker linker = Linker.nativeLinker();

        StructLayout vec4Layout = MemoryLayout.structLayout(
                ValueLayout.JAVA_LONG.withName("a"),
                ValueLayout.JAVA_LONG.withName("b"),
                ValueLayout.JAVA_LONG.withName("c"),
                ValueLayout.JAVA_LONG.withName("d"));
        UnionLayout unionLayout = MemoryLayout.unionLayout(
                ValueLayout.JAVA_LONG.withName("i"),
                ValueLayout.JAVA_DOUBLE.withName("d"));

        try (Arena arena = Arena.ofConfined()) {
            SymbolLookup lib = SymbolLookup.libraryLookup(libPath, arena);

            // 1. Two 32-byte sret struct params + 32-byte sret struct return
            MethodHandle addVec4 = linker.downcallHandle(
                    lib.find("ffm25_add_vec4").orElseThrow(),
                    FunctionDescriptor.of(vec4Layout, vec4Layout, vec4Layout));
            MemorySegment lhs = arena.allocate(vec4Layout);
            MemorySegment rhs = arena.allocate(vec4Layout);
            for (int i = 0; i < 4; i++) {
                lhs.set(ValueLayout.JAVA_LONG, (long) i * 8L, i + 1L);
                rhs.set(ValueLayout.JAVA_LONG, (long) i * 8L, (i + 1L) * 10L);
            }
            MemorySegment sumVec = (MemorySegment) addVec4.invokeExact((SegmentAllocator) arena, lhs, rhs);
            System.out.println("VEC4:"
                    + sumVec.get(ValueLayout.JAVA_LONG, 0) + ","
                    + sumVec.get(ValueLayout.JAVA_LONG, 8) + ","
                    + sumVec.get(ValueLayout.JAVA_LONG, 16) + ","
                    + sumVec.get(ValueLayout.JAVA_LONG, 24));

            // 2. Union by-value pass and return
            MethodHandle mulUnion = linker.downcallHandle(
                    lib.find("ffm25_mul_union_d").orElseThrow(),
                    FunctionDescriptor.of(unionLayout, unionLayout, ValueLayout.JAVA_DOUBLE));
            MemorySegment uIn = arena.allocate(unionLayout);
            uIn.set(ValueLayout.JAVA_DOUBLE, 0, 7.5);
            MemorySegment uOut = (MemorySegment) mulUnion.invokeExact((SegmentAllocator) arena, uIn, 3.0);
            System.out.println("UNION_MUL:" + uOut.get(ValueLayout.JAVA_DOUBLE, 0));

            MethodHandle unionBits = linker.downcallHandle(
                    lib.find("ffm25_union_bits").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_LONG, unionLayout));
            long bits = (long) unionBits.invokeExact(uOut);
            System.out.println("UNION_BITS_MATCH:" + (bits == Double.doubleToRawLongBits(22.5)));

            // 3. Mixed-type custom variadic function (int, long, double, char*)
            MethodHandle varFn = linker.downcallHandle(
                    lib.find("ffm25_varargs_mixed").orElseThrow(),
                    FunctionDescriptor.of(
                            ValueLayout.JAVA_DOUBLE,
                            ValueLayout.JAVA_INT,
                            ValueLayout.JAVA_INT,
                            ValueLayout.JAVA_LONG,
                            ValueLayout.JAVA_DOUBLE,
                            ValueLayout.ADDRESS),
                    Linker.Option.firstVariadicArg(1));
            MemorySegment cstr = arena.allocateFrom("ristretto");
            System.out.println("VARARGS:" + (double) varFn.invokeExact(100, 20, 3000L, 0.25, cstr));

            // 4. Pointer + FP upcall callback
            MethodHandle cbTarget = MethodHandles.lookup().findStatic(
                    Test.class, "scoreVec", MethodType.methodType(double.class, MemorySegment.class, double.class));
            MemorySegment stub = linker.upcallStub(
                    cbTarget,
                    FunctionDescriptor.of(ValueLayout.JAVA_DOUBLE, ValueLayout.ADDRESS, ValueLayout.JAVA_DOUBLE),
                    arena);
            MethodHandle callUp = linker.downcallHandle(
                    lib.find("ffm25_invoke_fp_upcall").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_DOUBLE, ValueLayout.ADDRESS, ValueLayout.ADDRESS, ValueLayout.JAVA_DOUBLE));
            System.out.println("UPCALL_VEC:" + (double) callUp.invokeExact(sumVec, stub, 0.5));

            // 5. captureCallState("errno") via stdlib strtod overflow
            SymbolLookup stdlib = linker.defaultLookup();
            StructLayout stateLayout = Linker.Option.captureStateLayout();
            VarHandle errnoVh = stateLayout.varHandle(MemoryLayout.PathElement.groupElement("errno"));
            MethodHandle strtod = linker.downcallHandle(
                    stdlib.find("strtod").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_DOUBLE, ValueLayout.ADDRESS, ValueLayout.ADDRESS),
                    Linker.Option.captureCallState("errno"));
            MemorySegment state = arena.allocate(stateLayout);
            MemorySegment huge = arena.allocateFrom("1e9999");
            double hugeVal = (double) strtod.invokeExact(state, huge, MemorySegment.NULL);
            int errno = (int) errnoVh.get(state, 0L);
            System.out.println("STRTOD_INF:" + Double.isInfinite(hugeVal) + ":ERRNO_NONZERO=" + (errno != 0));
        }
    }
}
