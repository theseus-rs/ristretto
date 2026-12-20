import java.lang.foreign.*;
import java.lang.invoke.MethodHandle;
import java.nio.file.Path;

public class Test {
    public static void main(String[] args) throws Throwable {
        String libDir = System.getProperty("java.library.path");
        Path libPath = Path.of(libDir, System.mapLibraryName("ffm21_structs"));
        Linker linker = Linker.nativeLinker();

        StructLayout pairLayout = MemoryLayout.structLayout(
                ValueLayout.JAVA_LONG.withName("a"),
                ValueLayout.JAVA_LONG.withName("b"));
        StructLayout quadLayout = MemoryLayout.structLayout(
                ValueLayout.JAVA_LONG.withName("a"),
                ValueLayout.JAVA_LONG.withName("b"),
                ValueLayout.JAVA_LONG.withName("c"),
                ValueLayout.JAVA_LONG.withName("d"));
        UnionLayout unionLayout = MemoryLayout.unionLayout(
                ValueLayout.JAVA_LONG.withName("as_i64"),
                ValueLayout.JAVA_DOUBLE.withName("as_f64"));

        try (Arena arena = Arena.ofConfined()) {
            SymbolLookup lib = SymbolLookup.libraryLookup(libPath, arena);

            // 1. 16-byte Pair64 by-value pass and return
            MethodHandle swapPair = linker.downcallHandle(
                    lib.find("ffm21_swap_pair").orElseThrow(),
                    FunctionDescriptor.of(pairLayout, pairLayout));
            MemorySegment pIn = arena.allocate(pairLayout);
            pIn.set(ValueLayout.JAVA_LONG, 0, 10L);
            pIn.set(ValueLayout.JAVA_LONG, 8, 20L);
            MemorySegment pOut = (MemorySegment) swapPair.invokeExact((SegmentAllocator) arena, pIn);
            System.out.println("PAIR:" + pOut.get(ValueLayout.JAVA_LONG, 0) + "," + pOut.get(ValueLayout.JAVA_LONG, 8));

            // 2. 32-byte Quad64 by-value pass and sret return
            MethodHandle scaleQuad = linker.downcallHandle(
                    lib.find("ffm21_scale_quad").orElseThrow(),
                    FunctionDescriptor.of(quadLayout, quadLayout, ValueLayout.JAVA_LONG));
            MemorySegment qIn = arena.allocate(quadLayout);
            qIn.set(ValueLayout.JAVA_LONG, 0, 2L);
            qIn.set(ValueLayout.JAVA_LONG, 8, -3L);
            qIn.set(ValueLayout.JAVA_LONG, 16, 5L);
            qIn.set(ValueLayout.JAVA_LONG, 24, 7L);
            MemorySegment qOut = (MemorySegment) scaleQuad.invokeExact((SegmentAllocator) arena, qIn, 10L);
            System.out.println("QUAD:"
                    + qOut.get(ValueLayout.JAVA_LONG, 0) + ","
                    + qOut.get(ValueLayout.JAVA_LONG, 8) + ","
                    + qOut.get(ValueLayout.JAVA_LONG, 16) + ","
                    + qOut.get(ValueLayout.JAVA_LONG, 24));

            // 3. UnionLayout by-value pass and return
            MethodHandle addUnion = linker.downcallHandle(
                    lib.find("ffm21_add_union_f64").orElseThrow(),
                    FunctionDescriptor.of(unionLayout, unionLayout, ValueLayout.JAVA_DOUBLE));
            MemorySegment uIn = arena.allocate(unionLayout);
            uIn.set(ValueLayout.JAVA_DOUBLE, 0, 12.25);
            MemorySegment uOut = (MemorySegment) addUnion.invokeExact((SegmentAllocator) arena, uIn, 3.5);
            System.out.println("UNION_F64:" + uOut.get(ValueLayout.JAVA_DOUBLE, 0));

            MethodHandle unionI64 = linker.downcallHandle(
                    lib.find("ffm21_union_to_i64").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_LONG, unionLayout));
            uIn.set(ValueLayout.JAVA_LONG, 0, 0x1234L);
            System.out.println("UNION_I64:" + Long.toHexString((long) unionI64.invokeExact(uIn)));

            // 4. Custom C variadic function
            MethodHandle varMix = linker.downcallHandle(
                    lib.find("ffm21_varargs_mix").orElseThrow(),
                    FunctionDescriptor.of(
                            ValueLayout.JAVA_DOUBLE,
                            ValueLayout.JAVA_INT,
                            ValueLayout.JAVA_INT,
                            ValueLayout.JAVA_LONG,
                            ValueLayout.JAVA_DOUBLE),
                    Linker.Option.firstVariadicArg(1));
            double vRes = (double) varMix.invokeExact(10, 20, 300L, 4.5);
            System.out.println("VARARGS:" + vRes);
        }
    }
}
