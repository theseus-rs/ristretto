import java.lang.invoke.*;
import java.lang.reflect.*;
import support.Checks;

public class Test {
    private int instanceCounter = 0;
    private static int staticCounter = 0;

    public synchronized void throwingInstance() {
        Checks.assertTrue(Thread.holdsLock(this), "instance lock held before throw");
        throw new IllegalArgumentException("instance fail");
    }

    public static synchronized void throwingStatic() {
        Checks.assertTrue(Thread.holdsLock(Test.class), "static lock held before throw");
        throw new IllegalStateException("static fail");
    }

    public synchronized void incrementInstance() {
        Checks.assertTrue(Thread.holdsLock(this), "instance lock held during increment");
        instanceCounter++;
    }

    public static synchronized void incrementStatic() {
        Checks.assertTrue(Thread.holdsLock(Test.class), "static lock held during increment");
        staticCounter++;
    }

    public static void main(String[] args) throws Throwable {
        Test target = new Test();

        // 1) Direct abrupt unwind releases instance & static monitors
        Checks.assertThrows(IllegalArgumentException.class, target::throwingInstance, "direct instance throw");
        Checks.assertFalse(Thread.holdsLock(target), "instance monitor released after direct throw");

        Checks.assertThrows(IllegalStateException.class, Test::throwingStatic, "direct static throw");
        Checks.assertFalse(Thread.holdsLock(Test.class), "static monitor released after direct throw");

        // 2) Reflective Method.invoke acquires and releases monitor on normal & abrupt completion
        Method incInst = Test.class.getMethod("incrementInstance");
        Method throwInst = Test.class.getMethod("throwingInstance");
        Method throwStat = Test.class.getMethod("throwingStatic");

        incInst.invoke(target);
        Checks.assertFalse(Thread.holdsLock(target), "released after reflective normal invoke");

        InvocationTargetException ite1 = Checks.assertThrows(InvocationTargetException.class,
            () -> throwInst.invoke(target), "reflective instance throw");
        Checks.assertTrue(ite1.getCause() instanceof IllegalArgumentException, "instance cause preserved");
        Checks.assertFalse(Thread.holdsLock(target), "released after reflective instance throw");

        InvocationTargetException ite2 = Checks.assertThrows(InvocationTargetException.class,
            () -> throwStat.invoke(null), "reflective static throw");
        Checks.assertTrue(ite2.getCause() instanceof IllegalStateException, "static cause preserved");
        Checks.assertFalse(Thread.holdsLock(Test.class), "released after reflective static throw");

        // 3) MethodHandle.invokeExact acquires and releases monitor on normal & abrupt completion
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        MethodHandle mhInc = lookup.findVirtual(Test.class, "incrementInstance", MethodType.methodType(void.class));
        MethodHandle mhThrow = lookup.findVirtual(Test.class, "throwingInstance", MethodType.methodType(void.class));

        mhInc.invokeExact(target);
        Checks.assertFalse(Thread.holdsLock(target), "released after MethodHandle normal invoke");

        boolean caught = false;
        try {
            mhThrow.invokeExact(target);
        } catch (IllegalArgumentException e) {
            caught = true;
        }
        Checks.assertTrue(caught, "MethodHandle throw propagated");
        Checks.assertFalse(Thread.holdsLock(target), "released after MethodHandle throw");

        // 4) Mutual exclusion under contention across direct, reflective, and static synchronized methods
        final int threads = 4;
        final int iters = 500;
        Thread[] workers = new Thread[threads];
        final Throwable[] errs = new Throwable[threads];
        for (int t = 0; t < threads; t++) {
            final int id = t;
            workers[t] = new Thread(() -> {
                try {
                    for (int i = 0; i < iters; i++) {
                        if ((id & 1) == 0) {
                            target.incrementInstance();
                        } else {
                            incInst.invoke(target);
                        }
                        Test.incrementStatic();
                    }
                } catch (Throwable e) {
                    errs[id] = e;
                }
            });
            workers[t].start();
        }
        for (int t = 0; t < threads; t++) {
            workers[t].join(10000);
            if (errs[t] != null) throw errs[t];
        }
        Checks.assertEquals(target.instanceCounter, 2 + threads * iters, "instance synchronized mutual exclusion");
        Checks.assertEquals(staticCounter, threads * iters, "static synchronized mutual exclusion");

        System.out.println("JLS.17.1.SYNC_METHOD_ABRUPT_AND_REFLECTIVE passed");
    }
}
