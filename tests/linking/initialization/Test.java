import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final List<String> ORDER = new ArrayList<>();

    static String record(String name) {
        ORDER.add(name);
        return name;
    }

    interface PlainSuper {
        String MARK = record("PlainSuper");
    }

    interface DefaultGrand {
        String MARK = record("DefaultGrand");
        default int grand() { return 1; }
    }

    interface PlainSub extends DefaultGrand {
        String MARK = record("PlainSub");
    }

    interface DefaultSecond {
        String MARK = record("DefaultSecond");
        default int second() { return 2; }
    }

    static class SuperClass {
        static { record("SuperClass"); }
    }

    static class SubClass extends SuperClass implements PlainSuper, PlainSub, DefaultSecond {
        static { record("SubClass"); }
    }

    static final AtomicInteger reentrantClinitCount = new AtomicInteger();

    static class Reentrant {
        static int before;
        static int after;
        static Reentrant instance;

        static {
            reentrantClinitCount.incrementAndGet();
            before = readStatic();
            instance = new Reentrant();
            after = 99;
        }

        static int readStatic() {
            return after + 1;
        }
    }

    static final CountDownLatch contendedEntered = new CountDownLatch(1);
    static final CountDownLatch contendedRelease = new CountDownLatch(1);
    static final AtomicInteger contendedClinitCount = new AtomicInteger();

    static class Contended {
        static int value;

        static {
            contendedClinitCount.incrementAndGet();
            contendedEntered.countDown();
            try {
                contendedRelease.await();
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
            value = 777;
        }
    }

    public static void main(String[] args) throws Throwable {
        defaultInterfaceOrder();
        reentrantInit();
        contendedInit();
        System.out.println("Initialization passed");
    }

    static void defaultInterfaceOrder() {
        new SubClass();
        List<String> expected = List.of("SuperClass", "DefaultGrand", "DefaultSecond", "SubClass");
        if (!expected.equals(ORDER)) {
            throw new AssertionError("unexpected initialization order: " + ORDER + " expected: " + expected);
        }
    }

    static void reentrantInit() {
        if (Reentrant.after != 99 || Reentrant.before != 1 || Reentrant.instance == null
                || reentrantClinitCount.get() != 1) {
            throw new AssertionError("reentrant initialization state invalid: count="
                    + reentrantClinitCount.get() + " before=" + Reentrant.before + " after=" + Reentrant.after);
        }
    }

    static void contendedInit() throws Throwable {
        int[] observed = new int[2];
        Throwable[] errors = new Throwable[2];
        Thread t1 = new Thread(() -> {
            try { observed[0] = Contended.value; } catch (Throwable t) { errors[0] = t; }
        });
        Thread t2 = new Thread(() -> {
            try {
                contendedEntered.await();
                observed[1] = Contended.value;
            } catch (Throwable t) {
                errors[1] = t;
            }
        });
        t1.start();
        t2.start();
        contendedEntered.await();
        // Give t2 a moment to block on Contended's initialization lock before releasing t1.
        Thread.sleep(30);
        contendedRelease.countDown();
        t1.join();
        t2.join();
        if (errors[0] != null) throw errors[0];
        if (errors[1] != null) throw errors[1];
        if (observed[0] != 777 || observed[1] != 777 || contendedClinitCount.get() != 1) {
            throw new AssertionError("contended initialization observed partial state: "
                    + observed[0] + ", " + observed[1] + " count=" + contendedClinitCount.get());
        }
    }
}
