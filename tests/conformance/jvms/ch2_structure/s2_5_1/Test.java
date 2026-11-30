public class Test {
    public static void main(String[] args) throws InterruptedException {
        final int[] results = new int[2];
        Thread t1 = new Thread(new Runnable() {
            public void run() {
                int s = 0;
                for (int i = 1; i <= 100; i++) { s += i; if ((i & 7) == 0) Thread.yield(); }
                results[0] = s;
            }
        });
        Thread t2 = new Thread(new Runnable() {
            public void run() {
                int s = 0;
                for (int i = 1; i <= 50; i++) { s += i * 2; if ((i & 7) == 0) Thread.yield(); }
                results[1] = s;
            }
        });
        t1.start(); t2.start(); t1.join(); t2.join();
        if (results[0] != 5050 || results[1] != 2550) throw new AssertionError("per-thread PC");
        System.out.println("JVMS.2.5.1 passed");
    }
}
