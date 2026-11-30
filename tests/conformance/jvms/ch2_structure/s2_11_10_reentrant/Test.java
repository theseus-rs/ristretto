import java.util.concurrent.CountDownLatch;
public class Test {
    public static void main(String[] args) throws InterruptedException {
        final Object lock = new Object();
        final CountDownLatch acquired = new CountDownLatch(1);
        final boolean[] otherEnteredEarly = new boolean[1];
        final boolean[] released = new boolean[1];
        Thread other = new Thread(new Runnable() {
            public void run() {
                try { acquired.await(); } catch (InterruptedException e) { return; }
                synchronized (lock) {
                    if (!released[0]) otherEnteredEarly[0] = true;
                }
            }
        });
        other.start();
        synchronized (lock) {
            synchronized (lock) {
                acquired.countDown();
                Thread.sleep(30);
            }
            // Still holding outer lock!
            Thread.sleep(30);
            released[0] = true;
        }
        other.join();
        if (otherEnteredEarly[0]) throw new AssertionError("other thread acquired monitor before count hit 0");
        System.out.println("JVMS.2.11.10.REENTRANT passed");
    }
}
