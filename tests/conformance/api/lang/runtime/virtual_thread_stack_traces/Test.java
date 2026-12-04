import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.locks.LockSupport;

public class Test {
    private static void innerFrame(CountDownLatch parked) {
        // 1. Throwable.getStackTrace inside mounted virtual thread
        StackTraceElement[] exTrace = new Throwable().getStackTrace();
        boolean exHasInner = exTrace.length > 0 && "innerFrame".equals(exTrace[0].getMethodName());
        boolean exEndsAtVtRun = exTrace.length > 0
                && "java.lang.VirtualThread".equals(exTrace[exTrace.length - 1].getClassName())
                && "run".equals(exTrace[exTrace.length - 1].getMethodName());
        boolean exHidesCarrier = true;
        for (StackTraceElement e : exTrace) {
            if (e.getClassName().contains("ForkJoinPool") || e.getClassName().contains("Continuation")) {
                exHidesCarrier = false;
            }
        }
        System.out.println("throwableOk=" + (exHasInner && exEndsAtVtRun && exHidesCarrier));

        // 2. Thread.currentThread().getStackTrace inside mounted virtual thread
        StackTraceElement[] curTrace = Thread.currentThread().getStackTrace();
        boolean curHasInner = false;
        boolean curHidesCarrier = true;
        for (StackTraceElement e : curTrace) {
            if ("innerFrame".equals(e.getMethodName())) {
                curHasInner = true;
            }
            if (e.getClassName().contains("ForkJoinPool") || e.getClassName().contains("Continuation")) {
                curHidesCarrier = false;
            }
        }
        boolean curEndsAtVtRun = curTrace.length > 0
                && "java.lang.VirtualThread".equals(curTrace[curTrace.length - 1].getClassName())
                && "run".equals(curTrace[curTrace.length - 1].getMethodName());
        System.out.println("currentThreadTraceOk=" + (curHasInner && curEndsAtVtRun && curHidesCarrier));

        // 3. StackWalker inside mounted virtual thread
        List<String> walked = StackWalker.getInstance().walk(stream ->
                stream.map(f -> f.getClassName() + "." + f.getMethodName()).toList());
        boolean walkHasInner = !walked.isEmpty() && walked.get(0).endsWith(".innerFrame");
        boolean walkEndsAtVtRun = !walked.isEmpty()
                && "java.lang.VirtualThread.run".equals(walked.get(walked.size() - 1));
        boolean walkHidesCarrier = walked.stream()
                .noneMatch(s -> s.contains("ForkJoinPool") || s.contains("Continuation"));
        System.out.println("stackWalkerOk=" + (walkHasInner && walkEndsAtVtRun && walkHidesCarrier));

        // 4. Park so main thread can inspect unmounted virtual thread stack trace
        parked.countDown();
        LockSupport.park();
    }

    private static void outerFrame(CountDownLatch parked) {
        innerFrame(parked);
    }

    public static void main(String[] args) throws Exception {
        CountDownLatch parked = new CountDownLatch(1);
        Thread vt = Thread.ofVirtual().start(() -> outerFrame(parked));
        parked.await();
        // Give VT time to finish parking and unmount
        Thread.sleep(60);

        StackTraceElement[] parkedTrace = vt.getStackTrace();
        boolean sawInner = false;
        boolean sawOuter = false;
        boolean sawVtRun = false;
        boolean hidesCarrier = true;
        for (StackTraceElement e : parkedTrace) {
            if ("innerFrame".equals(e.getMethodName())) sawInner = true;
            if ("outerFrame".equals(e.getMethodName())) sawOuter = true;
            if ("java.lang.VirtualThread".equals(e.getClassName()) && "run".equals(e.getMethodName())) sawVtRun = true;
            if (e.getClassName().contains("ForkJoinPool")) hidesCarrier = false;
        }
        System.out.println("parkedTraceOk=" + (sawInner && sawOuter && sawVtRun && hidesCarrier));

        LockSupport.unpark(vt);
        vt.join();
        System.out.println("terminatedTraceEmpty=" + (vt.getStackTrace().length == 0));
    }
}
