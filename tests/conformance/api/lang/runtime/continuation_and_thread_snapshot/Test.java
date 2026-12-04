import jdk.internal.vm.Continuation;
import jdk.internal.vm.ContinuationScope;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.locks.LockSupport;

public class Test {
    private static void helperYield(ContinuationScope scope, List<String> log, int n) {
        log.add("pre-" + n);
        Continuation.yield(scope);
        log.add("post-" + n);
    }

    public static void main(String[] args) throws Exception {
        // 1. Multi-step yield/resume + suspended Continuation.getStackTrace()
        ContinuationScope scope = new ContinuationScope("basic");
        List<String> log = new ArrayList<>();
        Continuation c = new Continuation(scope, () -> {
            int local = 10;
            helperYield(scope, log, local);
            local += 5;
            helperYield(scope, log, local);
            log.add("end-" + local);
        });
        c.run();
        boolean doneAfter1 = c.isDone();
        StackTraceElement[] suspendedTrace = c.getStackTrace();
        boolean sawHelper = false;
        for (StackTraceElement e : suspendedTrace) {
            if ("helperYield".equals(e.getMethodName())) {
                sawHelper = true;
            }
        }
        c.run();
        boolean doneAfter2 = c.isDone();
        c.run();
        boolean doneAfter3 = c.isDone();
        System.out.println("basicLog=" + String.join(",", log));
        System.out.println("doneSeq=" + doneAfter1 + "," + doneAfter2 + "," + doneAfter3);
        System.out.println("suspendedSawHelper=" + sawHelper);

        // 2. Nested ContinuationScopes (yield inner and yield outer)
        ContinuationScope outerScope = new ContinuationScope("outer");
        ContinuationScope innerScope = new ContinuationScope("inner");
        List<String> nestedLog = new ArrayList<>();
        Continuation outer = new Continuation(outerScope, () -> {
            nestedLog.add("O1");
            Continuation inner = new Continuation(innerScope, () -> {
                nestedLog.add("I1");
                Continuation.yield(innerScope);
                nestedLog.add("I2");
                Continuation.yield(outerScope);
                nestedLog.add("I3");
            });
            inner.run();
            nestedLog.add("O2");
            inner.run();
            nestedLog.add("O3");
            if (!inner.isDone()) {
                inner.run();
            }
            nestedLog.add("O4");
        });
        outer.run();
        nestedLog.add("M1");
        outer.run();
        System.out.println("nestedLog=" + String.join(",", nestedLog) + " outerDone=" + outer.isDone());

        // 3. Pin / unpin / CRITICAL_SECTION pinning + underflow IllegalStateException
        ContinuationScope pinScope = new ContinuationScope("pin");
        List<String> pinEvents = new ArrayList<>();
        Continuation pinCont = new Continuation(pinScope, () -> {
            Continuation.pin();
            boolean y1 = Continuation.yield(pinScope);
            pinEvents.add("pinnedYield=" + y1);
            Continuation.unpin();
            boolean y2 = Continuation.yield(pinScope);
            pinEvents.add("unpinnedYield=" + y2);
        }) {
            @Override
            protected void onPinned(Pinned reason) {
                pinEvents.add("onPinned=" + reason.name());
            }
        };
        pinCont.run();
        pinEvents.add("midDone=" + pinCont.isDone());
        pinCont.run();
        pinEvents.add("endDone=" + pinCont.isDone());
        // Unpin outside a continuation is a no-op; unpin underflow inside a continuation throws ISE.
        boolean outsideUnpinThrew = false;
        try {
            Continuation.unpin();
        } catch (IllegalStateException e) {
            outsideUnpinThrew = true;
        }
        boolean[] insideUnpinThrew = new boolean[1];
        new Continuation(pinScope, () -> {
            try {
                Continuation.unpin();
            } catch (IllegalStateException e) {
                insideUnpinThrew[0] = true;
            }
        }).run();
        System.out.println("pinEvents=" + pinEvents
                + " outsideUnpinThrew=" + outsideUnpinThrew
                + " insideUnpinThrew=" + insideUnpinThrew[0]);

        // 4. Exception propagation & finally + isDone == true
        List<String> exLog = new ArrayList<>();
        Continuation exCont = new Continuation(scope, () -> {
            try {
                exLog.add("try");
                Continuation.yield(scope);
                throw new RuntimeException("cont-err");
            } finally {
                exLog.add("finally");
            }
        });
        exCont.run();
        String exMsg = null;
        try {
            exCont.run();
        } catch (RuntimeException e) {
            exMsg = e.getMessage();
        }
        System.out.println("exLog=" + String.join(",", exLog) + " exMsg=" + exMsg + " exDone=" + exCont.isDone());

        // 5. JDK 25 ThreadSnapshot.of(Thread) on platform thread, parked VT, and terminated VT
        if (Runtime.version().feature() >= 25) {
            Class<?> snapClass = Class.forName("jdk.internal.vm.ThreadSnapshot");
            Method ofMethod = snapClass.getDeclaredMethod("of", Thread.class);
            ofMethod.setAccessible(true);
            Method threadName = snapClass.getDeclaredMethod("threadName");
            threadName.setAccessible(true);
            Method threadState = snapClass.getDeclaredMethod("threadState");
            threadState.setAccessible(true);
            Method stackTrace = snapClass.getDeclaredMethod("stackTrace");
            stackTrace.setAccessible(true);

            Object mainSnap = ofMethod.invoke(null, Thread.currentThread());
            boolean mainOk = mainSnap != null
                    && Thread.currentThread().getName().equals(threadName.invoke(mainSnap))
                    && threadState.invoke(mainSnap) == Thread.State.RUNNABLE
                    && ((StackTraceElement[]) stackTrace.invoke(mainSnap)).length > 0;

            CountDownLatch parked = new CountDownLatch(1);
            Thread vt = Thread.ofVirtual().name("snap-vt").start(() -> {
                parked.countDown();
                LockSupport.park();
            });
            parked.await();
            Thread.sleep(60);
            Object vtSnap = ofMethod.invoke(null, vt);
            boolean vtOk = vtSnap != null
                    && "snap-vt".equals(threadName.invoke(vtSnap))
                    && threadState.invoke(vtSnap) == Thread.State.WAITING
                    && ((StackTraceElement[]) stackTrace.invoke(vtSnap)).length > 0;

            LockSupport.unpark(vt);
            vt.join();
            Object deadVtSnap = ofMethod.invoke(null, vt);
            boolean deadVtOk = deadVtSnap != null
                    && threadState.invoke(deadVtSnap) == Thread.State.TERMINATED
                    && ((StackTraceElement[]) stackTrace.invoke(deadVtSnap)).length == 0;
            Thread pt = new Thread(() -> {});
            pt.start();
            pt.join();
            Object deadPtSnap = ofMethod.invoke(null, pt);
            System.out.println("snapshotOk=" + (mainOk && vtOk && deadVtOk && deadPtSnap == null));
        } else {
            System.out.println("snapshotOk=true");
        }
    }
}
