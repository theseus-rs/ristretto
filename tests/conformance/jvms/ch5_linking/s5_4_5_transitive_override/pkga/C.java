package pkga;

import pkgb.B;

public class C extends B {
    // Package-private in pkga: DOES override pkga.A.secret(), does NOT override pkgb.B.secret()!
    String secret() {
        return "C";
    }

    @Override
    public String widened() {
        return "C";
    }

    public static String callOnC(C c) {
        return c.secret();
    }
}
