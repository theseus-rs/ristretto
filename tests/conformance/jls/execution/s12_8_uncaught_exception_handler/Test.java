import java.util.concurrent.atomic.AtomicReference;

public class Test {
    public static void main(String[] args) throws Exception {
        final AtomicReference<String> threadHandlerLog = new AtomicReference<String>("");
        final AtomicReference<String> groupHandlerLog = new AtomicReference<String>("");
        final AtomicReference<String> defaultHandlerLog = new AtomicReference<String>("");

        Thread.UncaughtExceptionHandler previousDefault = Thread.getDefaultUncaughtExceptionHandler();
        try {
            Thread.setDefaultUncaughtExceptionHandler(new Thread.UncaughtExceptionHandler() {
                @Override
                public void uncaughtException(Thread t, Throwable e) {
                    defaultHandlerLog.set(t.getName() + ":" + e.getMessage());
                }
            });

            ThreadGroup customGroup = new ThreadGroup("custom-ueh") {
                @Override
                public void uncaughtException(Thread t, Throwable e) {
                    groupHandlerLog.set(t.getName() + ":" + e.getMessage());
                }
            };

            // 1. Per-thread handler takes precedence over ThreadGroup and default.
            Thread t1 = new Thread(customGroup, new Runnable() {
                @Override
                public void run() {
                    throw new IllegalStateException("t1-err");
                }
            }, "worker-1");
            t1.setUncaughtExceptionHandler(new Thread.UncaughtExceptionHandler() {
                @Override
                public void uncaughtException(Thread t, Throwable e) {
                    threadHandlerLog.set(t.getName() + ":" + e.getMessage());
                }
            });
            t1.start();
            t1.join();

            // 2. ThreadGroup handler runs when no per-thread handler is set.
            Thread t2 = new Thread(customGroup, new Runnable() {
                @Override
                public void run() {
                    throw new IllegalArgumentException("t2-err");
                }
            }, "worker-2");
            t2.start();
            t2.join();

            // 3. Default handler runs when standard ThreadGroup delegates.
            Thread t3 = new Thread(new Runnable() {
                @Override
                public void run() {
                    throw new RuntimeException("t3-err");
                }
            }, "worker-3");
            t3.start();
            t3.join();

            System.out.println("THREAD:" + threadHandlerLog.get());
            System.out.println("GROUP:" + groupHandlerLog.get());
            System.out.println("DEFAULT:" + defaultHandlerLog.get());
        } finally {
            Thread.setDefaultUncaughtExceptionHandler(previousDefault);
        }
    }
}
