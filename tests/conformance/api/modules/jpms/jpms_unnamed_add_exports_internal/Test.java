import jdk.internal.misc.Unsafe;

public class Test {
    private static int probe(Object raw) {
        Unsafe u = Unsafe.getUnsafe();
        if (u == null) {
            throw new AssertionError("Unsafe.getUnsafe() returned null");
        }
        Class<?> cls = Unsafe.class;
        if (!"jdk.internal.misc.Unsafe".equals(cls.getName())) {
            throw new AssertionError("unexpected class name: " + cls.getName());
        }
        Unsafe[] arr = new Unsafe[1];
        arr[0] = (Unsafe) raw;
        return arr[0].addressSize();
    }

    public static void main(String[] args) {
        if (Test.class.getModule().isNamed()) {
            throw new AssertionError("Test must run in unnamed module");
        }
        if (!Object.class.getModule().isExported("jdk.internal.misc", Test.class.getModule())) {
            throw new AssertionError("jdk.internal.misc must be exported to unnamed module");
        }
        Object raw = Unsafe.getUnsafe();
        int size = 0;
        for (int i = 0; i < 50; i++) {
            size = probe(raw);
        }
        if (size != 4 && size != 8) {
            throw new AssertionError("unexpected addressSize: " + size);
        }
        System.out.println("unsafeClass=" + Unsafe.class.getName());
        System.out.println("API.MODULES.JPMS_UNNAMED_ADD_EXPORTS_INTERNAL passed");
    }
}
