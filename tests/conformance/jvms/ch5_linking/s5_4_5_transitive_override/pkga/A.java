package pkga;

public class A {
    String secret() {
        return "A";
    }

    public static String callOnA(A a) {
        return a.secret();
    }
}
