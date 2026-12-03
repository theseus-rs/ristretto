import java.lang.reflect.InvocationTargetException;
import support.*;

public class Test {
    static int recurseSync(Object lock, int depth, boolean throwAtBottom) {
        synchronized (lock) {
            Checks.assertTrue(Thread.holdsLock(lock), "holdsLock at depth " + depth);
            if (depth == 0) {
                if (throwAtBottom) {
                    throw new IllegalStateException("unwind");
                }
                return 42;
            }
            return recurseSync(lock, depth - 1, throwAtBottom);
        }
    }

    public static void main(String[] args) throws Throwable {
        final Object lock = new Object();
        for (int i = 0; i < 50; i++) {
            Checks.assertEquals(recurseSync(lock, 40, false), 42, "deep reentrant normal");
            Checks.assertFalse(Thread.holdsLock(lock), "lock released after normal unwind");
            try {
                recurseSync(lock, 40, true);
                throw new AssertionError("expected unwind exception");
            } catch (IllegalStateException expected) {
            }
            Checks.assertFalse(Thread.holdsLock(lock), "lock released after exception unwind");
        }

        // monitorenter on null throws NullPointerException
        Object nullLock = null;
        try {
            synchronized (nullLock) {
                throw new AssertionError("should not enter null monitor");
            }
        } catch (NullPointerException expected) {
        }

        // Unbalanced monitorexit throws IllegalMonitorStateException
        byte[] unbalanced = ClassBuilder.of("UnbalancedMonitor")
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "exitUnowned", "(Ljava/lang/Object;)V", 2, 1,
                c -> c.aload(0).monitorexit().returnVoid())
            .build();
        Class<?> cls = new MemoryLoader().define("UnbalancedMonitor", unbalanced);
        try {
            cls.getMethod("exitUnowned", Object.class).invoke(null, new Object());
            throw new AssertionError("expected IllegalMonitorStateException");
        } catch (InvocationTargetException e) {
            if (!(e.getCause() instanceof IllegalMonitorStateException)) {
                throw new AssertionError("expected IMSE, got " + e.getCause());
            }
        }
        System.out.println("JVMS.6.5.MONITOR_REENTRANT_UNWIND passed");
    }
}
