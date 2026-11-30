import java.lang.invoke.*;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicInteger;
import support.*;
public class Test {
    static final AtomicInteger bootstrapCalls = new AtomicInteger();
    static final CountDownLatch bootstrapEntered = new CountDownLatch(2);
    static final CountDownLatch bootstrapRelease = new CountDownLatch(1);
    public static CallSite concurrentBsm(MethodHandles.Lookup lookup, String name, MethodType type)
            throws InterruptedException {
        int id = bootstrapCalls.incrementAndGet();
        bootstrapEntered.countDown();
        bootstrapRelease.await();
        return new ConstantCallSite(MethodHandles.constant(int.class, id));
    }
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("ConcurrentIndy");
        int mh = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic, cb.cp().methodRef("Test", "concurrentBsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;"));
        int indy = cb.cp().invokeDynamic(cb.addBootstrapMethod(mh), "race", "()I");
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "invoke", "()I", 1, 0,
            c -> c.invokedynamic(indy).ireturn());
        Class<?> cls = new MemoryLoader().define("ConcurrentIndy", cb.build());
        final MethodHandle invoke = MethodHandles.lookup().findStatic(cls, "invoke", MethodType.methodType(int.class));
        final int[] results = new int[2];
        final Throwable[] errors = new Throwable[2];
        Thread t1 = new Thread(new Runnable() { public void run() { try { results[0] = (int) invoke.invokeExact(); } catch (Throwable t) { errors[0] = t; } } });
        Thread t2 = new Thread(new Runnable() { public void run() { try { results[1] = (int) invoke.invokeExact(); } catch (Throwable t) { errors[1] = t; } } });
        t1.start(); t2.start();
        bootstrapEntered.await();
        bootstrapRelease.countDown();
        t1.join(); t2.join();
        if (errors[0] != null) throw errors[0];
        if (errors[1] != null) throw errors[1];
        int settled = (int) invoke.invokeExact();
        if (results[0] != results[1] || results[0] != settled || (settled != 1 && settled != 2) || bootstrapCalls.get() != 2) {
            throw new AssertionError("concurrent bootstrap mismatch");
        }
        System.out.println("JVMS.5.4.3.6.CONCURRENCY passed");
    }
}
