package app;

import jdk.internal.misc.Unsafe;

public class Main {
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
        Module appMod = Main.class.getModule();
        if (!appMod.isNamed() || !"app.mod".equals(appMod.getName())) {
            throw new AssertionError("Main must run in named module app.mod");
        }
        if (!Object.class.getModule().isExported("jdk.internal.misc", appMod)) {
            throw new AssertionError("jdk.internal.misc must be exported to app.mod via --add-exports");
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
        System.out.println("API.MODULES.JPMS_NAMED_ADD_EXPORTS_INTERNAL passed");
    }
}
