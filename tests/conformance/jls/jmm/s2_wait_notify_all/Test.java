public class Test {
    static final Object lock = new Object();
    static boolean go = false;
    static int waiting = 0;
    static int done = 0;
    public static void main(String[] args) throws Exception {
        Thread[] ts = new Thread[3];
        for (int i = 0; i < 3; i++) {
            ts[i] = new Thread(new Runnable() {
                public void run() {
                    synchronized (lock) {
                        waiting++;
                        lock.notifyAll();
                        while (!go) {
                            try { lock.wait(); } catch (InterruptedException e) { return; }
                        }
                        done++;
                    }
                }
            });
            ts[i].start();
        }
        synchronized (lock) {
            while (waiting < 3) lock.wait();
            go = true;
            lock.notifyAll();
        }
        for (Thread t : ts) t.join();
        if (done != 3) throw new AssertionError("done=" + done);
        System.out.println("JLS.17.2.WAIT_NOTIFY_ALL passed");
    }
}
