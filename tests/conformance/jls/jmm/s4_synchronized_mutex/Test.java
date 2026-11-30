public class Test {
    static final Object lock = new Object();
    static int counter = 0;
    public static void main(String[] args) throws Exception {
        Thread[] threads = new Thread[4];
        for (int i = 0; i < threads.length; i++) {
            threads[i] = new Thread(new Runnable() {
                public void run() {
                    for (int j = 0; j < 2500; j++) {
                        synchronized (lock) { counter++; }
                    }
                }
            });
            threads[i].start();
        }
        for (Thread t : threads) t.join();
        if (counter != 10000) throw new AssertionError("lost updates: " + counter);
        System.out.println("JLS.17.4.SYNCHRONIZED_MUTEX passed");
    }
}
