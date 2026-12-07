import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicReference;

public class Test {
    @SuppressWarnings("deprecation")
    public static void main(String[] args) throws Exception {
        final CountDownLatch started = new CountDownLatch(1);
        final CountDownLatch done = new CountDownLatch(1);
        final AtomicReference<String> workerOutcome = new AtomicReference<String>("NORMAL");

        Thread t = new Thread(new Runnable() {
            @Override
            public void run() {
                started.countDown();
                try {
                    done.await();
                } catch (InterruptedException e) {
                    workerOutcome.set("INTERRUPTED");
                } catch (ThreadDeath td) {
                    workerOutcome.set("THREAD_DEATH");
                    throw td;
                }
            }
        });
        t.start();
        started.await();

        String stopResult;
        try {
            t.stop();
            stopResult = "INVOKED";
        } catch (UnsupportedOperationException e) {
            stopResult = "UOE";
            done.countDown();
        }
        t.join(5000);
        if (t.isAlive()) {
            done.countDown();
            t.join(5000);
        }
        System.out.println("STOP:" + stopResult + " WORKER:" + workerOutcome.get());
    }
}
