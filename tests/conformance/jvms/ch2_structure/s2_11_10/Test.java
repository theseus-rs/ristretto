public class Test {
    public static void main(String[] args) throws InterruptedException {
        final Object lock = new Object();
        final boolean[] heldOnInterrupt = new boolean[1];
        final boolean[] ready = new boolean[1];
        Thread waiter = new Thread(new Runnable() {
            @Override public void run() {
                synchronized (lock) {
                    ready[0] = true;
                    lock.notifyAll();
                    try {
                        lock.wait();
                    } catch (InterruptedException e) {
                        heldOnInterrupt[0] = Thread.holdsLock(lock);
                    }
                }
            }
        });
        waiter.start();
        synchronized (lock) {
            while (!ready[0]) lock.wait();
            waiter.interrupt();
        }
        waiter.join();
        if (!heldOnInterrupt[0]) throw new AssertionError("monitor not reacquired on interrupt");
        System.out.println("JVMS.2.11.10 passed");
    }
}
