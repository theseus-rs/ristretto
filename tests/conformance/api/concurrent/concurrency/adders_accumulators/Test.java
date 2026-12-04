import java.util.concurrent.atomic.*;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        final LongAdder la = new LongAdder();
        final DoubleAdder da = new DoubleAdder();
        final LongAccumulator lacc = new LongAccumulator(Math::max, Long.MIN_VALUE);
        final DoubleAccumulator dacc = new DoubleAccumulator(Double::sum, 0.0);

        Thread[] threads = new Thread[4];
        for (int t = 0; t < threads.length; t++) {
            final int id = t;
            threads[t] = new Thread(() -> {
                for (int i = 1; i <= 250; i++) {
                    la.increment();
                    da.add(0.5);
                    lacc.accumulate((long) id * 1000 + i);
                    dacc.accumulate(1.0);
                }
            });
            threads[t].start();
        }
        for (Thread t : threads) t.join(10000);

        Checks.assertEquals(la.sum(), 1000L, "LongAdder sum");
        Checks.assertEquals(la.sumThenReset(), 1000L, "LongAdder sumThenReset");
        Checks.assertEquals(la.sum(), 0L, "LongAdder reset to 0");
        Checks.assertEquals(Double.doubleToRawLongBits(da.sum()), Double.doubleToRawLongBits(500.0), "DoubleAdder sum");
        Checks.assertEquals(lacc.get(), 3250L, "LongAccumulator max");
        Checks.assertEquals(Double.doubleToRawLongBits(dacc.get()), Double.doubleToRawLongBits(1000.0), "DoubleAccumulator sum");

        AtomicMarkableReference<String> amr = new AtomicMarkableReference<String>("init", false);
        Checks.assertTrue(amr.compareAndSet("init", "next", false, true), "AMR CAS");
        boolean[] mark = new boolean[1];
        Checks.assertEquals(amr.get(mark), "next", "AMR value");
        Checks.assertTrue(mark[0], "AMR mark");

        System.out.println("API.CONCURRENT.ADDERS_ACCUMULATORS passed");
    }
}
