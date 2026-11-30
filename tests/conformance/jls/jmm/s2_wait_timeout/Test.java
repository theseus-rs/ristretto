public class Test {
    public static void main(String[] args) throws Exception {
        Object lock = new Object();
        long start = System.nanoTime();
        synchronized (lock) { lock.wait(25L); }
        long elapsedMs = (System.nanoTime() - start) / 1_000_000L;
        if (elapsedMs < 10) throw new AssertionError("wait returned too early: " + elapsedMs);
        System.out.println("JLS.17.2.WAIT_TIMEOUT passed");
    }
}
