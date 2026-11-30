public class Test {
    static final Object lock = new Object();
    static volatile boolean entered = false;
    static volatile boolean caught = false;
    static volatile boolean cleared = false;
    public static void main(String[] args) throws Exception {
        Thread waiter = new Thread(new Runnable() {
            public void run() {
                synchronized (lock) {
                    entered = true;
                    try { lock.wait(5000L); } catch (InterruptedException e) {
                        caught = true;
                        cleared = !Thread.currentThread().isInterrupted();
                    }
                }
            }
        });
        waiter.start();
        while (!entered) Thread.yield();
        Thread.sleep(20);
        waiter.interrupt();
        waiter.join();
        if (!caught || !cleared) throw new AssertionError("caught=" + caught + " cleared=" + cleared);
        System.out.println("JLS.17.2.WAIT_INTERRUPT passed");
    }
}
