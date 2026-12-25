import java.lang.management.ManagementFactory;
import java.lang.management.ThreadInfo;
import java.lang.reflect.Method;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicBoolean;

public class Test {
    private static final Object SHARED_LOCK = new Object();
    private static long sharedCounter = 0L;

    private static boolean hasValidLambdaFrame(StackTraceElement[] stackTrace) {
        if (stackTrace == null) {
            return false;
        }
        for (StackTraceElement frame : stackTrace) {
            String className = frame.getClassName();
            if (className.contains("$$Lambda")) {
                return className.contains("/") && !className.contains("+0x");
            }
        }
        return false;
    }

    private static boolean hasInternalHiddenSeparator(StackTraceElement[] stackTrace) {
        if (stackTrace == null) {
            return false;
        }
        for (StackTraceElement frame : stackTrace) {
            if (frame.getClassName().contains("+0x") || frame.toString().contains("+0x")) {
                return true;
            }
        }
        return false;
    }

    private static long bumpLocked(long delta) {
        synchronized (SHARED_LOCK) {
            sharedCounter += delta;
            return sharedCounter;
        }
    }

    public static void main(String[] args) throws Exception {
        // 1. java.vm.info must be non-null and reflect execution mode (mixed vs interpreted).
        String vmInfo = System.getProperty("java.vm.info");
        String vmInfoMode;
        if (vmInfo == null) {
            vmInfoMode = "null";
        } else if (vmInfo.startsWith("mixed mode")) {
            vmInfoMode = "mixed";
        } else if (vmInfo.startsWith("interpreted mode")) {
            vmInfoMode = "interpreted";
        } else {
            vmInfoMode = "other:" + vmInfo;
        }
        System.out.println("vmInfoMode=" + vmInfoMode);

        // 2. Hidden/lambda class names in Thread.getAllStackTraces(), ThreadMXBean.dumpAllThreads(),
        //    Thread.getStackTrace(), and Throwable.getStackTrace() must use JEP 371 '/' suffixes
        //    (never internal '+0x') and preserve module/classloader metadata on JDK 11+.
        Runnable probe = () -> {
            StackTraceElement[] cur = Thread.currentThread().getStackTrace();
            StackTraceElement[] all = Thread.getAllStackTraces().get(Thread.currentThread());
            StackTraceElement[] thr = new Throwable().getStackTrace();
            ThreadInfo selfInfo = null;
            for (ThreadInfo info : ManagementFactory.getThreadMXBean().dumpAllThreads(false, false)) {
                if (info.getThreadId() == Thread.currentThread().getId()) {
                    selfInfo = info;
                    break;
                }
            }
            StackTraceElement[] dump = selfInfo != null ? selfInfo.getStackTrace() : null;
            boolean threadInfoClean = selfInfo != null && !selfInfo.toString().contains("+0x");
            System.out.println("traces allValid=" + hasValidLambdaFrame(all)
                    + " dumpValid=" + hasValidLambdaFrame(dump)
                    + " curClean=" + !hasInternalHiddenSeparator(cur)
                    + " allClean=" + !hasInternalHiddenSeparator(all)
                    + " thrClean=" + !hasInternalHiddenSeparator(thr)
                    + " dumpClean=" + !hasInternalHiddenSeparator(dump)
                    + " threadInfoClean=" + threadInfoClean);

            try {
                Method getModuleName = StackTraceElement.class.getMethod("getModuleName");
                Method getClassLoaderName = StackTraceElement.class.getMethod("getClassLoaderName");
                boolean dumpHasMgmtModule = false;
                boolean dumpHasAppLoader = false;
                if (dump != null) {
                    for (StackTraceElement frame : dump) {
                        Object mod = getModuleName.invoke(frame);
                        Object loader = getClassLoaderName.invoke(frame);
                        if ("java.management".equals(mod)) {
                            dumpHasMgmtModule = true;
                        }
                        if (frame.getClassName().contains("$$Lambda") && "app".equals(loader)) {
                            dumpHasAppLoader = true;
                        }
                    }
                }
                System.out.println("jdk11Meta mgmtModule=" + dumpHasMgmtModule
                        + " appLoader=" + dumpHasAppLoader);
            } catch (NoSuchMethodException ignored) {
                System.out.println("jdk11Meta skipped=java8");
            } catch (Exception ex) {
                throw new RuntimeException(ex);
            }
        };
        probe.run();

        // 3. Shared synchronized monitor alternating across threads while a busy peer runs
        //    must stay consistent without livelocking or losing updates.
        for (int i = 0; i < 1000; i++) {
            bumpLocked(1L);
        }
        final AtomicBoolean stopBusy = new AtomicBoolean(false);
        Thread busy = new Thread(() -> {
            long x = 1L;
            while (!stopBusy.get()) {
                for (int i = 0; i < 2000; i++) {
                    x = x * 31L + i;
                }
            }
            if (x == 0L) {
                System.out.println("busy=" + x);
            }
        }, "busy-peer");
        busy.setDaemon(true);
        busy.start();

        final int rounds = 200;
        final CountDownLatch workerDone = new CountDownLatch(1);
        Thread peer = new Thread(() -> {
            for (int r = 0; r < rounds; r++) {
                bumpLocked(2L);
                bumpLocked(3L);
                bumpLocked(5L);
            }
            workerDone.countDown();
        }, "monitor-peer");
        peer.start();
        for (int r = 0; r < rounds; r++) {
            bumpLocked(7L);
            bumpLocked(11L);
            bumpLocked(13L);
        }
        workerDone.await();
        peer.join();
        stopBusy.set(true);
        busy.join(2000L);
        System.out.println("sharedCounter=" + bumpLocked(0L));
    }
}
