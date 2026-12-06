import java.util.concurrent.CountedCompleter;
import java.util.concurrent.ForkJoinPool;
import java.util.concurrent.ForkJoinTask;
import java.util.concurrent.RecursiveTask;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final class SumTask extends RecursiveTask<Long> {
        final int lo, hi;
        SumTask(int lo, int hi) { this.lo = lo; this.hi = hi; }
        @Override
        protected Long compute() {
            if (hi - lo <= 64) {
                long s = 0;
                for (int i = lo; i < hi; i++) s += i;
                return Long.valueOf(s);
            }
            int mid = (lo + hi) >>> 1;
            SumTask left = new SumTask(lo, mid);
            SumTask right = new SumTask(mid, hi);
            left.fork();
            long r = right.compute().longValue();
            long l = left.join().longValue();
            return Long.valueOf(l + r);
        }
    }

    static final class TreeCount extends CountedCompleter<Void> {
        final int depth;
        final AtomicInteger leaves;
        TreeCount(CountedCompleter<?> parent, int depth, AtomicInteger leaves) {
            super(parent);
            this.depth = depth;
            this.leaves = leaves;
        }
        @Override
        public void compute() {
            if (depth == 0) {
                leaves.incrementAndGet();
            } else {
                setPendingCount(2);
                new TreeCount(this, depth - 1, leaves).fork();
                new TreeCount(this, depth - 1, leaves).fork();
            }
            tryComplete();
        }
    }

    public static void main(String[] args) throws Exception {
        ForkJoinPool pool = new ForkJoinPool(2);
        try {
            long sum = pool.invoke(new SumTask(0, 1000)).longValue();
            System.out.println("SUM:" + sum);

            AtomicInteger leaves = new AtomicInteger();
            pool.invoke(new TreeCount(null, 5, leaves));
            System.out.println("LEAVES:" + leaves.get());

            // External submission + ManagedBlocker
            final AtomicInteger blockedVal = new AtomicInteger();
            ForkJoinTask<Integer> ext = pool.submit(new java.util.concurrent.Callable<Integer>() {
                @Override
                public Integer call() throws Exception {
                    ForkJoinPool.managedBlock(new ForkJoinPool.ManagedBlocker() {
                        boolean done;
                        @Override
                        public boolean block() {
                            blockedVal.set(99);
                            done = true;
                            return true;
                        }
                        @Override
                        public boolean isReleasable() {
                            return done;
                        }
                    });
                    return Integer.valueOf(blockedVal.get());
                }
            });
            System.out.println("EXT_BLOCKER:" + ext.get(10, TimeUnit.SECONDS));
        } finally {
            pool.shutdown();
            pool.awaitTermination(5, TimeUnit.SECONDS);
        }
    }
}
