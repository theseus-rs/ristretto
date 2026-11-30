public class Test {
    static int counter;
    static synchronized void inc() { counter++; }
    public static void main(String[] args) {
        final Object lock = new Object();
        synchronized (lock) { inc(); }
        try {
            synchronized (lock) {
                inc();
                throw new RuntimeException("release");
            }
        } catch (RuntimeException expected) {}
        if (counter != 2 || Thread.holdsLock(lock)) throw new AssertionError("sync");
        System.out.println("JVMS.3.14 passed");
    }
}
