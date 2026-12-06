package pkga;

public class A {
    String secret() {
        return "A";
    }

    String widened() {
        return "A";
    }

    public static String callWidened(A receiver) {
        return receiver.widened();
    }

    public static String callOnA(A a) {
        return a.secret();
    }
}
