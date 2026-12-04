import java.lang.foreign.*;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.util.Map;

public class Test {
    private static MethodHandle absHandle;

    // Re-entrant upcall that itself performs a native downcall (`abs`) inside `qsort`.
    private static int compareByAbsValue(MemorySegment a, MemorySegment b) {
        int va = a.reinterpret(4).get(ValueLayout.JAVA_INT, 0);
        int vb = b.reinterpret(4).get(ValueLayout.JAVA_INT, 0);
        try {
            int aa = (int) absHandle.invokeExact(va);
            int ab = (int) absHandle.invokeExact(vb);
            int cmp = Integer.compare(aa, ab);
            return cmp != 0 ? cmp : Integer.compare(va, vb);
        } catch (Throwable t) {
            throw new RuntimeException(t);
        }
    }

    public static void main(String[] args) throws Throwable {
        Linker linker = Linker.nativeLinker();
        SymbolLookup stdlib = linker.defaultLookup();

        // 1. Linker.canonicalLayouts() checks
        Map<String, MemoryLayout> layouts = linker.canonicalLayouts();
        System.out.println("has_int=" + (layouts.get("int").byteSize() == 4));
        System.out.println("has_double=" + (layouts.get("double").byteSize() == 8));
        System.out.println("has_void_star=" + (layouts.get("void*").byteSize() == ValueLayout.ADDRESS.byteSize()));

        // 2. Nested downcall (qsort) -> upcall (compareByAbsValue) -> downcall (abs)
        absHandle = linker.downcallHandle(
            stdlib.find("abs").orElseThrow(),
            FunctionDescriptor.of(ValueLayout.JAVA_INT, ValueLayout.JAVA_INT)
        );
        MethodHandle qsort = linker.downcallHandle(
            stdlib.find("qsort").orElseThrow(),
            FunctionDescriptor.ofVoid(
                ValueLayout.ADDRESS,
                ValueLayout.JAVA_LONG,
                ValueLayout.JAVA_LONG,
                ValueLayout.ADDRESS
            )
        );
        MethodHandle cmpMH = MethodHandles.lookup().findStatic(
            Test.class,
            "compareByAbsValue",
            MethodType.methodType(int.class, MemorySegment.class, MemorySegment.class)
        );
        FunctionDescriptor cmpDesc = FunctionDescriptor.of(
            ValueLayout.JAVA_INT,
            ValueLayout.ADDRESS,
            ValueLayout.ADDRESS
        );
        try (Arena arena = Arena.ofConfined()) {
            MemorySegment stub = linker.upcallStub(cmpMH, cmpDesc, arena);
            MemorySegment arr = arena.allocateFrom(ValueLayout.JAVA_INT, new int[] { -10, 3, -1, 1, -3, 0, 5 });
            qsort.invokeExact(arr, 7L, 4L, stub);
            StringBuilder sb = new StringBuilder();
            for (int i = 0; i < 7; i++) {
                if (i > 0) sb.append(',');
                sb.append(arr.getAtIndex(ValueLayout.JAVA_INT, i));
            }
            System.out.println("nested_qsort_abs=" + sb);
        }

        // 3. critical(true) direct heap arrays across int[], long[], double[] via memcmp & memcpy
        MethodHandle criticalMemcmp = linker.downcallHandle(
            stdlib.find("memcmp").orElseThrow(),
            FunctionDescriptor.of(
                ValueLayout.JAVA_INT,
                ValueLayout.ADDRESS,
                ValueLayout.ADDRESS,
                ValueLayout.JAVA_LONG
            ),
            Linker.Option.critical(true)
        );
        MethodHandle criticalMemcpy = linker.downcallHandle(
            stdlib.find("memcpy").orElseThrow(),
            FunctionDescriptor.of(
                ValueLayout.ADDRESS,
                ValueLayout.ADDRESS,
                ValueLayout.ADDRESS,
                ValueLayout.JAVA_LONG
            ),
            Linker.Option.critical(true)
        );

        int[] intSrc = { 10, 20, 30, 40 };
        int[] intDst = new int[4];
        MemorySegment ignored1 = (MemorySegment) criticalMemcpy.invokeExact(
            MemorySegment.ofArray(intDst),
            MemorySegment.ofArray(intSrc),
            16L
        );
        int eqInt = (int) criticalMemcmp.invokeExact(
            MemorySegment.ofArray(intSrc),
            MemorySegment.ofArray(intDst),
            16L
        );
        System.out.println("critical_int_copy=" + (eqInt == 0) + ":" + intDst[0] + "," + intDst[3] + ":" + (ignored1.address() != 0));

        long[] longSrc = { 100L, 200L, 300L };
        long[] longDst = new long[3];
        MemorySegment ignored2 = (MemorySegment) criticalMemcpy.invokeExact(
            MemorySegment.ofArray(longDst).asSlice(8, 16),
            MemorySegment.ofArray(longSrc).asSlice(8, 16),
            16L
        );
        System.out.println("critical_long_slice=" + longDst[0] + "," + longDst[1] + "," + longDst[2] + ":" + (ignored2.address() != 0));

        double[] dblSrc = { 1.5, 2.25, 3.75 };
        double[] dblDst = new double[3];
        MemorySegment ignored3 = (MemorySegment) criticalMemcpy.invokeExact(
            MemorySegment.ofArray(dblDst),
            MemorySegment.ofArray(dblSrc),
            24L
        );
        System.out.println("critical_double=" + dblDst[0] + "," + dblDst[1] + "," + dblDst[2] + ":" + (ignored3.address() != 0));
    }
}
