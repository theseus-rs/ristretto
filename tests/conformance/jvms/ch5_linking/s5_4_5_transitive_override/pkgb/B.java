package pkgb;

import pkga.A;

public class B extends A {
    // Package-private in pkgb: does NOT override pkga.A.secret()!
    String secret() {
        return "B";
    }

    public static String callOnB(B b) {
        return b.secret();
    }
}
