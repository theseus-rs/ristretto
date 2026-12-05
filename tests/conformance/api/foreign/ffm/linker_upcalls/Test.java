import java.lang.foreign.*;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;

public class Test {
    private static Arena activeConfinedArena;
    private static MemorySegment confinedCounter;

    private static int compareInts(MemorySegment a, MemorySegment b) {
        // Access a confined Arena segment inside the upcall to verify thread ownership preservation.
        if (confinedCounter != null && activeConfinedArena != null) {
            int calls = confinedCounter.get(ValueLayout.JAVA_INT, 0);
            confinedCounter.set(ValueLayout.JAVA_INT, 0, calls + 1);
        }
        int va = a.reinterpret(4).get(ValueLayout.JAVA_INT, 0);
        int vb = b.reinterpret(4).get(ValueLayout.JAVA_INT, 0);
        return Integer.compare(va, vb);
    }

    private static int comparePairsByDouble(MemorySegment a, MemorySegment b) {
        MemorySegment sa = a.reinterpret(16);
        MemorySegment sb = b.reinterpret(16);
        double da = sa.get(ValueLayout.JAVA_DOUBLE, 8);
        double db = sb.get(ValueLayout.JAVA_DOUBLE, 8);
        return Double.compare(da, db);
    }

    private static long weightedSum(long a, long b, long c, long d, long e, long f, long g, long h, long i) {
        return a + 2*b + 3*c + 4*d + 5*e + 6*f + 7*g + 8*h + 9*i;
    }

    private static MethodHandle nativeIdentity(Linker linker, Arena arena, ValueLayout layout) {
        FunctionDescriptor signature = FunctionDescriptor.of(layout, layout);
        MemorySegment callback = linker.upcallStub(MethodHandles.identity(layout.carrier()), signature, arena);
        return linker.downcallHandle(callback, signature);
    }

    private static void checkScalarCallbacks(Linker linker, Arena arena) throws Throwable {
        MethodHandle flag = nativeIdentity(linker, arena, ValueLayout.JAVA_BOOLEAN);
        MethodHandle octet = nativeIdentity(linker, arena, ValueLayout.JAVA_BYTE);
        MethodHandle half = nativeIdentity(linker, arena, ValueLayout.JAVA_SHORT);
        MethodHandle codeUnit = nativeIdentity(linker, arena, ValueLayout.JAVA_CHAR);
        if ((boolean) flag.invokeExact(false) || !(boolean) flag.invokeExact(true)
                || (byte) octet.invokeExact((byte) -120) != -120
                || (short) half.invokeExact((short) -30000) != -30000
                || (char) codeUnit.invokeExact('\ufffe') != '\ufffe') {
            throw new AssertionError("narrow integer callback");
        }
        MethodHandle single = nativeIdentity(linker, arena, ValueLayout.JAVA_FLOAT);
        MethodHandle wide = nativeIdentity(linker, arena, ValueLayout.JAVA_DOUBLE);
        if (Float.floatToRawIntBits((float) single.invokeExact(-0.0f)) != Float.floatToRawIntBits(-0.0f)
                || (double) wide.invokeExact(-125.5) != -125.5) {
            throw new AssertionError("floating point callback");
        }
        MemorySegment segment = arena.allocate(8);
        MethodHandle pointer = nativeIdentity(linker, arena, ValueLayout.ADDRESS);
        if (((MemorySegment) pointer.invokeExact(segment)).address() != segment.address()
                || ((MemorySegment) pointer.invokeExact(MemorySegment.NULL)).address() != 0L) {
            throw new AssertionError("address callback");
        }
    }

    public static void main(String[] args) throws Throwable {
        Linker linker = Linker.nativeLinker();
        SymbolLookup stdlib = linker.defaultLookup();

        MethodHandle qsort = linker.downcallHandle(
            stdlib.find("qsort").orElseThrow(),
            FunctionDescriptor.ofVoid(
                ValueLayout.ADDRESS,
                ValueLayout.JAVA_LONG,
                ValueLayout.JAVA_LONG,
                ValueLayout.ADDRESS
            )
        );
        MethodHandle bsearch = linker.downcallHandle(
            stdlib.find("bsearch").orElseThrow(),
            FunctionDescriptor.of(
                ValueLayout.ADDRESS,
                ValueLayout.ADDRESS,
                ValueLayout.ADDRESS,
                ValueLayout.JAVA_LONG,
                ValueLayout.JAVA_LONG,
                ValueLayout.ADDRESS
            )
        );

        FunctionDescriptor cmpDesc = FunctionDescriptor.of(
            ValueLayout.JAVA_INT,
            ValueLayout.ADDRESS,
            ValueLayout.ADDRESS
        );
        MethodHandle cmpIntsMH = MethodHandles.lookup().findStatic(
            Test.class,
            "compareInts",
            MethodType.methodType(int.class, MemorySegment.class, MemorySegment.class)
        );
        MethodHandle cmpPairsMH = MethodHandles.lookup().findStatic(
            Test.class,
            "comparePairsByDouble",
            MethodType.methodType(int.class, MemorySegment.class, MemorySegment.class)
        );

        // 1. qsort int array + confined Arena access inside upcall + bsearch
        try (Arena arena = Arena.ofConfined()) {
            activeConfinedArena = arena;
            confinedCounter = arena.allocate(ValueLayout.JAVA_INT);
            confinedCounter.set(ValueLayout.JAVA_INT, 0, 0);

            MemorySegment comparatorStub = linker.upcallStub(cmpIntsMH, cmpDesc, arena);
            int[] unsorted = { 42, -7, 19, 0, 100, 3, -50, 8 };
            MemorySegment arr = arena.allocateFrom(ValueLayout.JAVA_INT, unsorted);

            qsort.invokeExact(arr, (long) unsorted.length, 4L, comparatorStub);

            StringBuilder sorted = new StringBuilder();
            for (int i = 0; i < unsorted.length; i++) {
                if (i > 0) sorted.append(',');
                sorted.append(arr.getAtIndex(ValueLayout.JAVA_INT, i));
            }
            System.out.println("qsort_ints=" + sorted);
            System.out.println("confined_calls_positive=" + (confinedCounter.get(ValueLayout.JAVA_INT, 0) > 0));

            MemorySegment key = arena.allocate(ValueLayout.JAVA_INT);
            key.set(ValueLayout.JAVA_INT, 0, 19);
            MemorySegment found = (MemorySegment) bsearch.invokeExact(
                key, arr, (long) unsorted.length, 4L, comparatorStub
            );
            System.out.println("bsearch_found=" + found.reinterpret(4).get(ValueLayout.JAVA_INT, 0));

            key.set(ValueLayout.JAVA_INT, 0, 999);
            MemorySegment missing = (MemorySegment) bsearch.invokeExact(
                key, arr, (long) unsorted.length, 4L, comparatorStub
            );
            System.out.println("bsearch_missing=" + (missing.address() == 0L));
        } finally {
            activeConfinedArena = null;
            confinedCounter = null;
        }

        // 2. qsort struct array (16-byte structs with int + double)
        try (Arena arena = Arena.ofConfined()) {
            MemorySegment pairStub = linker.upcallStub(cmpPairsMH, cmpDesc, arena);
            MemorySegment pairs = arena.allocate(16L * 4L, 8);
            int[] ids = { 1, 2, 3, 4 };
            double[] weights = { 3.5, 1.25, 4.75, 2.0 };
            for (int i = 0; i < 4; i++) {
                pairs.set(ValueLayout.JAVA_INT, i * 16L, ids[i]);
                pairs.set(ValueLayout.JAVA_DOUBLE, i * 16L + 8L, weights[i]);
            }
            qsort.invokeExact(pairs, 4L, 16L, pairStub);
            StringBuilder out = new StringBuilder();
            for (int i = 0; i < 4; i++) {
                if (i > 0) out.append(',');
                out.append(pairs.get(ValueLayout.JAVA_INT, i * 16L))
                   .append(':')
                   .append(pairs.get(ValueLayout.JAVA_DOUBLE, i * 16L + 8L));
            }
            System.out.println("qsort_pairs=" + out);
        }

        // Nine arguments exercise stack slots in both directions on all supported ABIs.
        try (Arena arena = Arena.ofConfined()) {
            checkScalarCallbacks(linker, arena);
            ValueLayout.OfLong l = ValueLayout.JAVA_LONG;
            FunctionDescriptor desc = FunctionDescriptor.of(l, l, l, l, l, l, l, l, l, l);
            MethodHandle target = MethodHandles.lookup().findStatic(Test.class, "weightedSum", desc.toMethodType());
            MethodHandle roundTrip = linker.downcallHandle(linker.upcallStub(target, desc, arena), desc);
            long sum = (long) roundTrip.invokeExact(1L, 2L, 3L, 4L, 5L, 6L, 7L, 8L, 9L);
            if (sum != 285L) throw new AssertionError("stack arguments: " + sum);
        }

        // 3. Repeated upcall stub creation and Arena.close() cleanup
        for (int i = 0; i < 8; i++) {
            try (Arena arena = Arena.ofConfined()) {
                MemorySegment stub = linker.upcallStub(cmpIntsMH, cmpDesc, arena);
                if (stub.address() == 0L) {
                    throw new AssertionError("null upcall stub");
                }
            }
        }
        System.out.println("stub_lifecycle=ok");
    }
}
