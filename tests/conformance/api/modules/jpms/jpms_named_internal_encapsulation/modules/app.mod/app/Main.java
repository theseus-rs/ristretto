package app;

public class Main {
    private static String checkDenied(Runnable action) {
        try {
            action.run();
            return "ALLOWED";
        } catch (IllegalAccessError e) {
            return "IllegalAccessError";
        }
    }

    public static void main(String[] args) {
        Module appMod = Main.class.getModule();
        if (!appMod.isNamed() || !"app.mod".equals(appMod.getName())) {
            throw new AssertionError("Main must run in named module app.mod");
        }
        if (Object.class.getModule().isExported("jdk.internal.misc", appMod)) {
            throw new AssertionError("jdk.internal.misc must not be exported to app.mod");
        }
        // Exported java.base API must remain accessible
        if (!"ok".equals(String.valueOf("ok"))) {
            throw new AssertionError("exported java.base access failed");
        }
        Object probeObj = new Object();
        for (int i = 0; i < 3; i++) {
            String r1 = checkDenied(InternalProbe::callStatic);
            String r2 = checkDenied(InternalProbe::loadClassLiteral);
            String r3 = checkDenied(InternalProbe::allocateArray);
            String r4 = checkDenied(() -> InternalProbe.castObject(probeObj));
            if (i == 0) {
                System.out.println("invokestatic=" + r1);
                System.out.println("ldc=" + r2);
                System.out.println("anewarray=" + r3);
                System.out.println("checkcast=" + r4);
            } else if (!"IllegalAccessError".equals(r1)
                || !"IllegalAccessError".equals(r2)
                || !"IllegalAccessError".equals(r3)
                || !"IllegalAccessError".equals(r4)) {
                throw new AssertionError("unexpected access on iteration " + i);
            }
        }
        System.out.println("API.MODULES.JPMS_NAMED_INTERNAL_ENCAPSULATION passed");
    }
}
