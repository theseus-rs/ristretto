import java.lang.foreign.*;
import java.lang.invoke.MethodHandle;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.atomic.AtomicReference;

public class Test {
    public static void main(String[] args) throws Throwable {
        // 1. Confined Arena cross-thread WrongThreadException + LIFO reinterpret cleanup
        List<String> order = new ArrayList<>();
        try (Arena confined = Arena.ofConfined()) {
            MemorySegment seg = confined.allocate(16, 8);
            seg.set(ValueLayout.JAVA_LONG, 0, 777L);

            MemorySegment.ofAddress(0x100L).reinterpret(8, confined, s -> order.add("A"));
            MemorySegment.ofAddress(0x200L).reinterpret(8, confined, s -> order.add("B"));
            MemorySegment.ofAddress(0x300L).reinterpret(8, confined, s -> order.add("C"));

            AtomicReference<String> readOutcome = new AtomicReference<>();
            AtomicReference<String> closeOutcome = new AtomicReference<>();
            Thread other = new Thread(() -> {
                try {
                    seg.get(ValueLayout.JAVA_LONG, 0);
                    readOutcome.set("OK");
                } catch (WrongThreadException e) {
                    readOutcome.set("WTE");
                }
                try {
                    confined.close();
                    closeOutcome.set("OK");
                } catch (WrongThreadException e) {
                    closeOutcome.set("WTE");
                }
            });
            other.start();
            other.join();
            System.out.println("CONFINED_OTHER_THREAD:" + readOutcome.get() + "," + closeOutcome.get());
        }
        System.out.println("CLEANUP_LIFO:" + order);

        // 2. Shared Arena multi-threaded reads and post-close IllegalStateException
        MemorySegment sharedSeg;
        try (Arena shared = Arena.ofShared()) {
            sharedSeg = shared.allocate(32, 8);
            for (int i = 0; i < 4; i++) {
                sharedSeg.setAtIndex(ValueLayout.JAVA_LONG, i, (i + 1) * 100L);
            }
            long[] sums = new long[2];
            Thread[] workers = new Thread[2];
            for (int t = 0; t < 2; t++) {
                final int idx = t;
                workers[t] = new Thread(() -> {
                    long s = 0;
                    for (int i = 0; i < 4; i++) {
                        s += sharedSeg.getAtIndex(ValueLayout.JAVA_LONG, i);
                    }
                    sums[idx] = s;
                });
                workers[t].start();
            }
            for (Thread w : workers) {
                w.join();
            }
            System.out.println("SHARED_SUMS:" + sums[0] + "," + sums[1]);
        }
        try {
            sharedSeg.get(ValueLayout.JAVA_LONG, 0);
            System.out.println("SHARED_POST_CLOSE:OK");
        } catch (IllegalStateException e) {
            System.out.println("SHARED_POST_CLOSE:ISE");
        }

        // 3. Linker.Option.critical(true) on heap int[] and double[] slices
        String libDir = System.getProperty("java.library.path");
        Path libPath = Path.of(libDir, System.mapLibraryName("ffm25_life"));
        Linker linker = Linker.nativeLinker();
        try (Arena arena = Arena.ofConfined()) {
            SymbolLookup lib = SymbolLookup.libraryLookup(libPath, arena);
            MethodHandle sumI32 = linker.downcallHandle(
                    lib.find("ffm25_sum_i32_critical").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_LONG, ValueLayout.ADDRESS, ValueLayout.JAVA_INT),
                    Linker.Option.critical(true));
            MethodHandle sumF64 = linker.downcallHandle(
                    lib.find("ffm25_sum_f64_critical").orElseThrow(),
                    FunctionDescriptor.of(ValueLayout.JAVA_DOUBLE, ValueLayout.ADDRESS, ValueLayout.JAVA_INT),
                    Linker.Option.critical(true));

            int[] ints = { 99, 10, 20, 30, 40, 99 };
            MemorySegment intSlice = MemorySegment.ofArray(ints).asSlice(4, 16);
            System.out.println("CRIT_I32:" + (long) sumI32.invokeExact(intSlice, 4));

            double[] doubles = { 99.0, 1.25, 2.5, 3.75, 99.0 };
            MemorySegment dblSlice = MemorySegment.ofArray(doubles).asSlice(8, 24);
            System.out.println("CRIT_F64:" + (double) sumF64.invokeExact(dblSlice, 3));
        }
    }
}
