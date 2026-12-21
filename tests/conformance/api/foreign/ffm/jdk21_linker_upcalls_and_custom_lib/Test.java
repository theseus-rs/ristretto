import java.lang.foreign.*;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.nio.file.Path;

public class Test {
    private static MethodHandle nativeDoubleHandle;

    static long foldStep(long acc, int i) {
        // Re-entrant downcall inside upcall (upcall target must not declare checked exceptions)
        try {
            int doubled = (int) nativeDoubleHandle.invokeExact(i);
            return acc + doubled;
        } catch (Throwable t) {
            throw new RuntimeException(t);
        }
    }

    static double fpCallback(double x, int scale) {
        return x * scale - 1.25;
    }

    static int sumPtr(MemorySegment ptr, int len) {
        MemorySegment sized = ptr.reinterpret((long) len * 4L);
        int sum = 0;
        for (int i = 0; i < len; i++) {
            sum += sized.getAtIndex(ValueLayout.JAVA_INT, i);
        }
        return sum;
    }

    public static void main(String[] args) throws Throwable {
        String libDir = System.getProperty("java.library.path");
        Path libPath = Path.of(libDir, System.mapLibraryName("ffm21_upcall"));
        Linker linker = Linker.nativeLinker();
        MethodHandles.Lookup lookup = MethodHandles.lookup();

        try (Arena arena = Arena.ofConfined()) {
            SymbolLookup lib = SymbolLookup.libraryLookup(libPath, arena);

            nativeDoubleHandle = linker.downcallHandle(
                    lib.find("ffm21_double_val").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_INT, ValueLayout.JAVA_INT));

            // 1. Re-entrant downcall -> upcall -> downcall
            MethodHandle foldTarget = lookup.findStatic(
                    Test.class, "foldStep", MethodType.methodType(long.class, long.class, int.class));
            MemorySegment foldStub = linker.upcallStub(
                    foldTarget,
                    FunctionDescriptor.of(ValueLayout.JAVA_LONG, ValueLayout.JAVA_LONG, ValueLayout.JAVA_INT),
                    arena);
            MethodHandle foldFn = linker.downcallHandle(
                    lib.find("ffm21_fold").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_LONG, ValueLayout.JAVA_INT, ValueLayout.JAVA_LONG, ValueLayout.ADDRESS));
            System.out.println("REENTRANT_FOLD:" + (long) foldFn.invokeExact(5, 100L, foldStub));

            // 2. Floating-point upcall
            MethodHandle fpTarget = lookup.findStatic(
                    Test.class, "fpCallback", MethodType.methodType(double.class, double.class, int.class));
            MemorySegment fpStub = linker.upcallStub(
                    fpTarget,
                    FunctionDescriptor.of(ValueLayout.JAVA_DOUBLE, ValueLayout.JAVA_DOUBLE, ValueLayout.JAVA_INT),
                    arena);
            MethodHandle fpFn = linker.downcallHandle(
                    lib.find("ffm21_transform_fp").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_DOUBLE, ValueLayout.JAVA_DOUBLE, ValueLayout.ADDRESS, ValueLayout.JAVA_INT));
            System.out.println("FP_UPCALL:" + (double) fpFn.invokeExact(3.5, fpStub, 4));

            // 3. Pointer-bearing upcall
            MethodHandle ptrTarget = lookup.findStatic(
                    Test.class, "sumPtr", MethodType.methodType(int.class, MemorySegment.class, int.class));
            MemorySegment ptrStub = linker.upcallStub(
                    ptrTarget,
                    FunctionDescriptor.of(ValueLayout.JAVA_INT, ValueLayout.ADDRESS, ValueLayout.JAVA_INT),
                    arena);
            MethodHandle visitFn = linker.downcallHandle(
                    lib.find("ffm21_visit_array").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_INT, ValueLayout.ADDRESS, ValueLayout.JAVA_INT, ValueLayout.ADDRESS));
            MemorySegment buf = arena.allocateArray(ValueLayout.JAVA_INT, new int[] { 10, 20, 30, 40 });
            System.out.println("PTR_UPCALL:" + (int) visitFn.invokeExact(buf, 4, ptrStub));
        }
    }
}
