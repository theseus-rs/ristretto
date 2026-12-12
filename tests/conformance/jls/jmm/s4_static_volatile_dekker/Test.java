import java.util.concurrent.CyclicBarrier;

public class Test {
    static volatile int x = 0;
    static volatile int y = 0;
    static volatile Object rx = null;
    static volatile Object ry = null;

    static int stepInt1() {
        x = 1;
        return y;
    }

    static int stepInt2() {
        y = 1;
        return x;
    }

    static Object stepRef1(Object marker) {
        rx = marker;
        return ry;
    }

    static Object stepRef2(Object marker) {
        ry = marker;
        return rx;
    }

    public static void main(String[] args) throws Exception {
        final Object marker = new Object();
        for (int i = 0; i < 200; i++) {
            stepInt1();
            stepInt2();
            stepRef1(marker);
            stepRef2(marker);
        }

        final int rounds = 500;
        final CyclicBarrier start = new CyclicBarrier(2);
        final CyclicBarrier end = new CyclicBarrier(2);
        final int[] r1 = new int[1];
        final int[] r2 = new int[1];
        final Object[] o1 = new Object[1];
        final Object[] o2 = new Object[1];
        final Throwable[] failure = new Throwable[1];

        Thread t1 = new Thread(new Runnable() {
            public void run() {
                try {
                    for (int i = 0; i < rounds; i++) {
                        start.await();
                        r1[0] = stepInt1();
                        end.await();
                        start.await();
                        o1[0] = stepRef1(marker);
                        end.await();
                    }
                } catch (Throwable t) {
                    synchronized (failure) {
                        if (failure[0] == null) {
                            failure[0] = t;
                        }
                    }
                    start.reset();
                    end.reset();
                }
            }
        });
        Thread t2 = new Thread(new Runnable() {
            public void run() {
                try {
                    for (int i = 0; i < rounds; i++) {
                        x = 0;
                        y = 0;
                        start.await();
                        r2[0] = stepInt2();
                        end.await();
                        if (r1[0] == 0 && r2[0] == 0) {
                            throw new AssertionError("static volatile int Dekker violated at round " + i);
                        }
                        rx = null;
                        ry = null;
                        start.await();
                        o2[0] = stepRef2(marker);
                        end.await();
                        if (o1[0] == null && o2[0] == null) {
                            throw new AssertionError("static volatile Object Dekker violated at round " + i);
                        }
                    }
                } catch (Throwable t) {
                    synchronized (failure) {
                        if (failure[0] == null) {
                            failure[0] = t;
                        }
                    }
                    start.reset();
                    end.reset();
                }
            }
        });
        t1.start();
        t2.start();
        t1.join();
        t2.join();
        if (failure[0] != null) {
            throw new AssertionError(failure[0]);
        }
        System.out.println("JLS.17.4.STATIC_VOLATILE_DEKKER passed");
    }
}
