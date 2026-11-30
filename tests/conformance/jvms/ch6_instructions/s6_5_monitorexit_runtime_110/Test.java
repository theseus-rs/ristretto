import java.util.concurrent.CountDownLatch;
import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("ExitForeignMon").withMethod(9, "run", "(Ljava/lang/Object;)V", 1, 1,
            c -> c.aload(0).monitorexit().returnVoid()).build();
        final Class<?> cls = new MemoryLoader().define("ExitForeignMon", bytes);
        final Object lock = new Object();
        final CountDownLatch held = new CountDownLatch(1), done = new CountDownLatch(1);
        Thread owner = new Thread(new Runnable() {
            public void run() {
                synchronized (lock) {
                    held.countDown();
                    try { done.await(); } catch (InterruptedException e) {}
                }
            }
        });
        owner.start();
        held.await();
        try {
            cls.getMethod("run", Object.class).invoke(null, lock);
            throw new AssertionError("expected IllegalMonitorStateException");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IllegalMonitorStateException)) throw e.getCause();
        } finally {
            done.countDown();
            owner.join();
        }
        System.out.println("JVMS.6.5.MONITOREXIT.RUNTIME-110 passed");
    }
}
