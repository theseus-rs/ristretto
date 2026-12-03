import support.Checks;

public class Test {
    static int plainA;
    static int plainB;
    static volatile boolean stage1Done;
    static final Object lock = new Object();
    static boolean stage2Done;
    static int finalObserved;

    public static void main(String[] args) throws Exception {
        for (int iter = 0; iter < 50; iter++) {
            plainA = 0;
            plainB = 0;
            stage1Done = false;
            stage2Done = false;
            finalObserved = 0;

            final int expected = iter + 1;
            Thread t1 = new Thread(() -> {
                plainA = expected;
                stage1Done = true;
            });
            Thread t2 = new Thread(() -> {
                while (!stage1Done) {
                    Thread.yield();
                }
                int a = plainA;
                synchronized (lock) {
                    plainB = a * 2;
                    stage2Done = true;
                    lock.notifyAll();
                }
            });
            Thread t3 = new Thread(() -> {
                synchronized (lock) {
                    while (!stage2Done) {
                        try {
                            lock.wait(1000);
                        } catch (InterruptedException e) {
                            Thread.currentThread().interrupt();
                        }
                    }
                    finalObserved = plainA + plainB;
                }
            });
            t3.start();
            t2.start();
            t1.start();
            t1.join(5000);
            t2.join(5000);
            t3.join(5000);
            Checks.assertEquals(finalObserved, expected * 3, "transitive HB mismatch at iter " + iter);
        }
        System.out.println("JLS.17.4.HAPPENS_BEFORE_TRANSITIVITY passed");
    }
}
