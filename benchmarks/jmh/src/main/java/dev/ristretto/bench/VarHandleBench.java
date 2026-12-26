package dev.ristretto.bench;

import java.lang.invoke.MethodHandles;
import java.lang.invoke.VarHandle;
import java.util.concurrent.TimeUnit;
import org.openjdk.jmh.annotations.Benchmark;
import org.openjdk.jmh.annotations.BenchmarkMode;
import org.openjdk.jmh.annotations.Fork;
import org.openjdk.jmh.annotations.Measurement;
import org.openjdk.jmh.annotations.Mode;
import org.openjdk.jmh.annotations.OutputTimeUnit;
import org.openjdk.jmh.annotations.Scope;
import org.openjdk.jmh.annotations.State;
import org.openjdk.jmh.annotations.Warmup;

/**
 * {@link VarHandle} acquire/release and CAS memory-order benchmarks (Java 11, 17, 21, and 25).
 */
@BenchmarkMode(Mode.AverageTime)
@OutputTimeUnit(TimeUnit.NANOSECONDS)
@Warmup(iterations = 3, time = 1)
@Measurement(iterations = 5, time = 1)
@Fork(1)
@State(Scope.Benchmark)
public class VarHandleBench {
    private static final VarHandle VALUE_VH;

    static {
        try {
            VALUE_VH = MethodHandles.lookup()
                .findVarHandle(VarHandleBench.class, "volField", long.class);
        } catch (ReflectiveOperationException e) {
            throw new ExceptionInInitializerError(e);
        }
    }

    public volatile long volField = 17L;

    @Benchmark
    public long varHandleVolatileReadWrite() {
        long prev = (long) VALUE_VH.getAcquire(this);
        VALUE_VH.setRelease(this, prev + 1L);
        return prev;
    }

    @Benchmark
    public long varHandleCompareAndSet() {
        long cur = (long) VALUE_VH.getVolatile(this);
        VALUE_VH.compareAndSet(this, cur, cur + 1L);
        return cur;
    }
}
