import support.Checks;

public class Test {
    public static void main(String[] args) {
        long t1 = System.nanoTime();
        long t2 = System.nanoTime();
        Checks.assertTrue(t2 - t1 >= 0L, "nanoTime monotonic");
        Checks.assertTrue(System.currentTimeMillis() > 1_500_000_000_000L, "currentTimeMillis reasonable");

        Checks.assertEquals(System.identityHashCode(null), 0, "identityHashCode(null) == 0");
        Object a = new Object();
        Checks.assertEquals(System.identityHashCode(a), System.identityHashCode(a), "stable identityHashCode");

        String key = "ristretto.conformance.prop.test";
        Checks.assertTrue(System.getProperty(key) == null, "prop initially absent");
        Checks.assertTrue(System.setProperty(key, "val1") == null, "setProperty returns previous null");
        Checks.assertEquals(System.getProperty(key), "val1", "getProperty");
        Checks.assertEquals(System.setProperty(key, "val2"), "val1", "setProperty returns previous");
        Checks.assertEquals(System.clearProperty(key), "val2", "clearProperty returns old");
        Checks.assertEquals(System.getProperty(key, "fallback"), "fallback", "default after clear");

        Checks.assertTrue(System.getenv() != null, "getenv map non-null");
        Checks.assertTrue(System.lineSeparator().equals("\n") || System.lineSeparator().equals("\r\n"), "lineSeparator");
        System.out.println("os.arch=" + System.getProperty("os.arch"));

        Runtime rt = Runtime.getRuntime();
        Checks.assertTrue(rt.availableProcessors() >= 1, "availableProcessors >= 1");
        Checks.assertTrue(rt.totalMemory() > 0 && rt.maxMemory() >= rt.totalMemory(), "memory invariants");
        Checks.assertTrue(rt.freeMemory() >= 0 && rt.freeMemory() <= rt.totalMemory(), "freeMemory <= totalMemory");

        System.out.println("API.LANG.SYSTEM_RUNTIME_ENV passed");
    }
}
