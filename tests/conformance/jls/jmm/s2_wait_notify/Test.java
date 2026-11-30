public class Test {
    static final Object lock = new Object();
    static boolean signaled = false;
    public static void main(String[] args) throws Exception {
        Thread notifier = new Thread(new Runnable() {
            public void run() {
                try { Thread.sleep(20); } catch (InterruptedException ignored) {}
                synchronized (lock) { signaled = true; lock.notify(); }
            }
        });
        synchronized (lock) {
            notifier.start();
            while (!signaled) { lock.wait(); }
        }
        notifier.join();
        if (!signaled) throw new AssertionError("not signaled");
        System.out.println("JLS.17.2.WAIT_NOTIFY passed");
    }
}
