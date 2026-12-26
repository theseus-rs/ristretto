package dev.ristretto.bench;

import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.ForkJoinPool;
import java.util.concurrent.RecursiveTask;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.locks.ReentrantLock;
import org.openjdk.jmh.annotations.Benchmark;
import org.openjdk.jmh.annotations.BenchmarkMode;
import org.openjdk.jmh.annotations.Fork;
import org.openjdk.jmh.annotations.Measurement;
import org.openjdk.jmh.annotations.Mode;
import org.openjdk.jmh.annotations.OutputTimeUnit;
import org.openjdk.jmh.annotations.Param;
import org.openjdk.jmh.annotations.Scope;
import org.openjdk.jmh.annotations.Setup;
import org.openjdk.jmh.annotations.State;
import org.openjdk.jmh.annotations.Threads;
import org.openjdk.jmh.annotations.Warmup;

@BenchmarkMode(Mode.AverageTime)
@OutputTimeUnit(TimeUnit.MICROSECONDS)
@Warmup(iterations = 2, time = 1)
@Measurement(iterations = 4, time = 1)
@Fork(1)
@State(Scope.Benchmark)
public class ConcurrencyVirtualThreadsBench {
    private final Object monitor = new Object();
    private final ReentrantLock lock = new ReentrantLock();
    private long guardedCounter;
    private ConcurrentHashMap<Integer, Long> map;

    @Param({"1000"})
    public int virtualThreadCount;

    @Setup
    public void setup() {
        map = new ConcurrentHashMap<>(1024);
        for (int i = 0; i < 1024; i++) {
            map.put(i, (long) i);
        }
    }

    @Benchmark
    @Threads(1)
    public long synchronizedUncontended() {
        synchronized (monitor) {
            return ++guardedCounter;
        }
    }

    @Benchmark
    @Threads(4)
    public long synchronizedContended4T() {
        synchronized (monitor) {
            return ++guardedCounter;
        }
    }

    @Benchmark
    @Threads(4)
    public long reentrantLockContended4T() {
        lock.lock();
        try {
            return ++guardedCounter;
        } finally {
            lock.unlock();
        }
    }

    @Benchmark
    @Threads(4)
    public long concurrentHashMapCompute4T() {
        int key = (int) (Thread.currentThread().threadId() & 1023L);
        return map.merge(key, 1L, Long::sum);
    }

    @Benchmark
    @Threads(1)
    public long virtualThreadFanoutJoin() throws Exception {
        AtomicLong sum = new AtomicLong();
        CountDownLatch latch = new CountDownLatch(virtualThreadCount);
        try (ExecutorService exec = Executors.newVirtualThreadPerTaskExecutor()) {
            for (int i = 0; i < virtualThreadCount; i++) {
                final int id = i;
                exec.execute(() -> {
                    Thread.yield();
                    sum.addAndGet(id);
                    latch.countDown();
                });
            }
            latch.await();
        }
        return sum.get();
    }

    private static final class SumTask extends RecursiveTask<Long> {
        private final int lo;
        private final int hi;

        SumTask(int lo, int hi) {
            this.lo = lo;
            this.hi = hi;
        }

        @Override
        protected Long compute() {
            if (hi - lo <= 256) {
                long s = 0;
                for (int i = lo; i < hi; i++) s += i;
                return s;
            }
            int mid = (lo + hi) >>> 1;
            SumTask left = new SumTask(lo, mid);
            left.fork();
            long rightRes = new SumTask(mid, hi).compute();
            return rightRes + left.join();
        }
    }

    @Benchmark
    @Threads(1)
    public long forkJoinRecursiveSum() {
        return ForkJoinPool.commonPool().invoke(new SumTask(0, 16384));
    }
}
