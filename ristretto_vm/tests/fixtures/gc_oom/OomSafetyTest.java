public class OomSafetyTest {
    private static Throwable captureThrowable(int depth) {
        if (depth <= 0) {
            return new RuntimeException("deep-trace");
        }
        return captureThrowable(depth - 1);
    }

    public static boolean exerciseOomPaths() {
        Throwable prebuilt = captureThrowable(12);
        Object[] coarse = new Object[2048];
        Object[] fine = new Object[8192];
        int coarseCount = 0;
        int fineCount = 0;
        OutOfMemoryError caught = null;

        try {
            for (int i = 0; i < coarse.length; i++) {
                coarse[i] = new byte[65536];
                coarseCount = i + 1;
            }
        } catch (OutOfMemoryError e) {
            caught = e;
        }

        try {
            for (int i = 0; i < fine.length; i++) {
                fine[i] = new byte[1024];
                fineCount = i + 1;
            }
        } catch (OutOfMemoryError e) {
            caught = e;
        }

        if (caught == null) {
            return false;
        }

        // Exercise stack trace formatting, reflection, and string allocation while heap is full.
        // Every call must either succeed or throw a catchable OutOfMemoryError (never panic Rust).
        int handledOom = 0;
        for (int attempt = 0; attempt < 4; attempt++) {
            try {
                StackTraceElement[] trace = caught.getStackTrace();
                if (trace != null && trace.length > 0) {
                    trace[0].toString();
                }
            } catch (OutOfMemoryError e) {
                handledOom++;
            }
            try {
                StackTraceElement[] prebuiltTrace = prebuilt.getStackTrace();
                if (prebuiltTrace != null && prebuiltTrace.length > 0) {
                    prebuiltTrace[0].toString();
                }
            } catch (OutOfMemoryError e) {
                handledOom++;
            }
            try {
                caught.toString();
            } catch (OutOfMemoryError e) {
                handledOom++;
            }
            try {
                OomSafetyTest.class.getDeclaredMethods();
            } catch (OutOfMemoryError e) {
                handledOom++;
            }
            try {
                new String("oom-probe-" + attempt + "-" + coarseCount + "-" + fineCount).intern();
            } catch (OutOfMemoryError e) {
                handledOom++;
            }
            // Free a tiny slice on each iteration so we test both exact-full and near-full OOM.
            for (int k = 0; k < 4 && fineCount > 0; k++) {
                fine[--fineCount] = null;
            }
        }

        // Release all ballast and verify clean recovery.
        coarse = null;
        fine = null;
        System.gc();

        StackTraceElement[] recoveredTrace = prebuilt.getStackTrace();
        return recoveredTrace != null
            && recoveredTrace.length > 0
            && OomSafetyTest.class.getDeclaredMethods().length > 0
            && handledOom >= 0;
    }
}
