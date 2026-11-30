import java.util.concurrent.*;
public class Test {
    static class SumTask extends RecursiveTask<Integer> {
        final int lo, hi;
        SumTask(int lo, int hi) { this.lo = lo; this.hi = hi; }
        @Override protected Integer compute() {
            if (hi - lo <= 10) { int s = 0; for (int i = lo; i <= hi; i++) s += i; return s; }
            int mid = (lo + hi) >>> 1;
            SumTask left = new SumTask(lo, mid);
            left.fork();
            return new SumTask(mid + 1, hi).compute() + left.join();
        }
    }
    public static void main(String[] args) throws Exception {
        ExecutorService pool = Executors.newFixedThreadPool(2);
        try {
            Future<Integer> f = pool.submit(() -> 21 * 2);
            if (f.get() != 42) throw new AssertionError("executor");
        } finally { pool.shutdown(); }
        ForkJoinPool fjp = new ForkJoinPool(2);
        try {
            if (fjp.invoke(new SumTask(1, 100)) != 5050) throw new AssertionError("forkjoin");
        } finally { fjp.shutdown(); }
        System.out.println("API.CONCURRENT.EXECUTORS_FORK_JOIN passed");
    }
}
