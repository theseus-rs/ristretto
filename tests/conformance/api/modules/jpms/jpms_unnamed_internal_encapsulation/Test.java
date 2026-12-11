public class Test {
    private static String checkDenied(Runnable action) {
        try {
            action.run();
            return "ALLOWED";
        } catch (IllegalAccessError e) {
            return "IllegalAccessError";
        }
    }

    public static void main(String[] args) {
        if (Test.class.getModule().isNamed()) {
            throw new AssertionError("Test must run in unnamed module");
        }
        // Exported java.base API must remain accessible
        if (!"42".equals(String.valueOf(42))) {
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
        System.out.println("API.MODULES.JPMS_UNNAMED_INTERNAL_ENCAPSULATION passed");
    }
}
