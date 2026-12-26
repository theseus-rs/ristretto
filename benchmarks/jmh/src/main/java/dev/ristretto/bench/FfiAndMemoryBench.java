package dev.ristretto.bench;

import java.lang.foreign.Arena;
import java.lang.foreign.FunctionDescriptor;
import java.lang.foreign.Linker;
import java.lang.foreign.MemorySegment;
import java.lang.foreign.ValueLayout;
import java.lang.invoke.MethodHandle;
import java.nio.ByteBuffer;
import java.util.concurrent.TimeUnit;
import org.openjdk.jmh.annotations.Benchmark;
import org.openjdk.jmh.annotations.BenchmarkMode;
import org.openjdk.jmh.annotations.Fork;
import org.openjdk.jmh.annotations.Measurement;
import org.openjdk.jmh.annotations.Mode;
import org.openjdk.jmh.annotations.OutputTimeUnit;
import org.openjdk.jmh.annotations.Scope;
import org.openjdk.jmh.annotations.Setup;
import org.openjdk.jmh.annotations.State;
import org.openjdk.jmh.annotations.TearDown;
import org.openjdk.jmh.annotations.Warmup;

@BenchmarkMode(Mode.AverageTime)
@OutputTimeUnit(TimeUnit.NANOSECONDS)
@Warmup(iterations = 3, time = 1)
@Measurement(iterations = 5, time = 1)
@Fork(1)
@State(Scope.Benchmark)
public class FfiAndMemoryBench {
    private Arena arena;
    private MemorySegment src;
    private MemorySegment dst;
    private MemorySegment cString;
    private MethodHandle strlenHandle;
    private ByteBuffer directBuf;
    private ByteBuffer heapBuf;

    @Setup
    public void setup() {
        arena = Arena.ofShared();
        src = arena.allocate(4096, 8);
        dst = arena.allocate(4096, 8);
        for (long i = 0; i < 4096; i += 8) {
            src.set(ValueLayout.JAVA_LONG, i, i * 17L + 3L);
        }
        cString = arena.allocateFrom("ristretto-ffm-downcall-benchmark-string");
        Linker linker = Linker.nativeLinker();
        var strlenSym = linker.defaultLookup().find("strlen").orElseThrow();
        strlenHandle = linker.downcallHandle(
            strlenSym,
            FunctionDescriptor.of(ValueLayout.JAVA_LONG, ValueLayout.ADDRESS)
        );
        directBuf = ByteBuffer.allocateDirect(4096);
        heapBuf = ByteBuffer.allocate(4096);
        for (int i = 0; i < 4096; i += 8) {
            directBuf.putLong(i, i * 31L);
            heapBuf.putLong(i, i * 31L);
        }
    }

    @TearDown
    public void tearDown() {
        arena.close();
    }

    @Benchmark
    public long ffmStrlenDowncall() throws Throwable {
        return (long) strlenHandle.invokeExact(cString);
    }

    @Benchmark
    public long memorySegmentBulkCopyAndSum() {
        MemorySegment.copy(src, 0, dst, 0, 4096);
        long acc = 0;
        for (long off = 0; off < 4096; off += 64) {
            acc += dst.get(ValueLayout.JAVA_LONG, off);
        }
        return acc;
    }

    @Benchmark
    public long directByteBufferStrideSum() {
        long acc = 0;
        for (int i = 0; i < 4096; i += 8) {
            acc += directBuf.getLong(i);
        }
        return acc;
    }

    @Benchmark
    public long heapByteBufferStrideSum() {
        long acc = 0;
        for (int i = 0; i < 4096; i += 8) {
            acc += heapBuf.getLong(i);
        }
        return acc;
    }
}
