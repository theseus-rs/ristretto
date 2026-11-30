import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicInteger;
public class Test {
    static final CountDownLatch entered = new CountDownLatch(1);
    static final CountDownLatch release = new CountDownLatch(1);
    static final AtomicInteger count = new AtomicInteger();
    static class Contended {
        static int value;
        static {
            count.incrementAndGet();
            entered.countDown();
            try { release.await(); } catch (InterruptedException e) { Thread.currentThread().interrupt(); }
            value = 777;
        }
    }
    public static void main(String[] args) throws Throwable {
        final int[] obs = new int[2];
        final Throwable[] errs = new Throwable[2];
        Thread t1 = new Thread(new Runnable() { public void run() { try { obs[0] = Contended.value; } catch (Throwable t) { errs[0] = t; } } });
        Thread t2 = new Thread(new Runnable() { public void run() { try { entered.await(); obs[1] = Contended.value; } catch (Throwable t) { errs[1] = t; } } });
        t1.start(); t2.start();
        entered.await();
        Thread.sleep(30);
        release.countDown();
        t1.join(); t2.join();
        if (errs[0] != null) throw errs[0];
        if (errs[1] != null) throw errs[1];
        if (obs[0] != 777 || obs[1] != 777 || count.get() != 1) throw new AssertionError("contended init");
        System.out.println("JVMS.5.5.CONTENDED passed");
    }
}
