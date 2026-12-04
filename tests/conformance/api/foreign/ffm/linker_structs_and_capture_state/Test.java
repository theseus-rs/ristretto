import java.lang.foreign.*;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.VarHandle;
import java.nio.charset.StandardCharsets;

public class Test {
    public static void main(String[] args) throws Throwable {
        Linker linker = Linker.nativeLinker();
        SymbolLookup stdlib = linker.defaultLookup();

        // 1. Small struct by-value return: struct div_t { int quot; int rem; } (8 bytes)
        StructLayout divLayout = MemoryLayout.structLayout(
            ValueLayout.JAVA_INT.withName("quot"),
            ValueLayout.JAVA_INT.withName("rem")
        );
        MethodHandle divFn = linker.downcallHandle(
            stdlib.find("div").orElseThrow(),
            FunctionDescriptor.of(divLayout, ValueLayout.JAVA_INT, ValueLayout.JAVA_INT)
        );

        // 2. Two-register struct by-value return (needsReturnBuffer): struct lldiv_t { long quot; long rem; } (16 bytes)
        StructLayout lldivLayout = MemoryLayout.structLayout(
            ValueLayout.JAVA_LONG.withName("quot"),
            ValueLayout.JAVA_LONG.withName("rem")
        );
        MethodHandle lldivFn = linker.downcallHandle(
            stdlib.find("lldiv").orElseThrow(),
            FunctionDescriptor.of(lldivLayout, ValueLayout.JAVA_LONG, ValueLayout.JAVA_LONG)
        );

        try (Arena arena = Arena.ofConfined()) {
            MemorySegment divRes = (MemorySegment) divFn.invokeExact((SegmentAllocator) arena, 107, 10);
            int q = divRes.get(ValueLayout.JAVA_INT, 0);
            int r = divRes.get(ValueLayout.JAVA_INT, 4);
            System.out.println("div=" + q + "," + r);

            MemorySegment lldivRes = (MemorySegment) lldivFn.invokeExact(
                (SegmentAllocator) arena,
                1_000_000_000_007L,
                1000L
            );
            long lq = lldivRes.get(ValueLayout.JAVA_LONG, 0);
            long lr = lldivRes.get(ValueLayout.JAVA_LONG, 8);
            System.out.println("lldiv=" + lq + "," + lr);
        }

        // 3. captureCallState("errno") via strtoll overflow
        StructLayout capturedLayout = Linker.Option.captureStateLayout();
        VarHandle errnoHandle = capturedLayout.varHandle(MemoryLayout.PathElement.groupElement("errno"));
        MethodHandle strtoll = linker.downcallHandle(
            stdlib.find("strtoll").orElseThrow(),
            FunctionDescriptor.of(
                ValueLayout.JAVA_LONG,
                ValueLayout.ADDRESS,
                ValueLayout.ADDRESS,
                ValueLayout.JAVA_INT
            ),
            Linker.Option.captureCallState("errno")
        );

        try (Arena arena = Arena.ofConfined()) {
            MemorySegment state = arena.allocate(capturedLayout);
            MemorySegment validNum = arena.allocateFrom("1234567890123");
            long parsed = (long) strtoll.invokeExact(state, validNum, MemorySegment.NULL, 10);
            System.out.println("strtoll_ok=" + parsed);

            MemorySegment overflowNum = arena.allocateFrom("99999999999999999999999999999999999999");
            long overflowRes = (long) strtoll.invokeExact(state, overflowNum, MemorySegment.NULL, 10);
            int capturedErrno = (int) errnoHandle.get(state, 0L);
            System.out.println("strtoll_overflow=" + (overflowRes == Long.MAX_VALUE) + ",errno_nonzero=" + (capturedErrno != 0));
        }

        // 4. Linker.Option.critical(true) with direct heap segments (byte[] and slices)
        MethodHandle criticalStrlen = linker.downcallHandle(
            stdlib.find("strlen").orElseThrow(),
            FunctionDescriptor.of(ValueLayout.JAVA_LONG, ValueLayout.ADDRESS),
            Linker.Option.critical(true)
        );
        MethodHandle criticalMemset = linker.downcallHandle(
            stdlib.find("memset").orElseThrow(),
            FunctionDescriptor.of(
                ValueLayout.ADDRESS,
                ValueLayout.ADDRESS,
                ValueLayout.JAVA_INT,
                ValueLayout.JAVA_LONG
            ),
            Linker.Option.critical(true)
        );
        MethodHandle criticalAbs = linker.downcallHandle(
            stdlib.find("abs").orElseThrow(),
            FunctionDescriptor.of(ValueLayout.JAVA_INT, ValueLayout.JAVA_INT),
            Linker.Option.critical(false)
        );

        byte[] heapStr = "prefix:heap-ffm-ok\0".getBytes(StandardCharsets.UTF_8);
        MemorySegment heapSlice = MemorySegment.ofArray(heapStr).asSlice(7);
        long heapLen = (long) criticalStrlen.invokeExact(heapSlice);
        System.out.println("critical_heap_strlen=" + heapLen);

        byte[] targetBuf = new byte[12];
        MemorySegment targetSlice = MemorySegment.ofArray(targetBuf).asSlice(2, 6);
        MemorySegment ignoredRet = (MemorySegment) criticalMemset.invokeExact(targetSlice, (int) 'Z', 6L);
        StringBuilder sb = new StringBuilder();
        for (byte b : targetBuf) {
            sb.append(b == 0 ? '.' : (char) b);
        }
        System.out.println("critical_heap_memset=" + sb + ",ret_nonzero=" + (ignoredRet.address() != 0));
        System.out.println("critical_abs=" + (int) criticalAbs.invokeExact(-999));
    }
}
