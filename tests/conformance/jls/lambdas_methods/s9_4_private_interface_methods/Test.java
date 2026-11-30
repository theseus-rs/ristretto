public class Test {
    interface Greeter {
        private static String prefix() { return "Hello, "; }
        private String wrap(String s) { return prefix() + s + "!"; }
        default String greet(String name) { return wrap(name); }
    }
    static class G implements Greeter {}
    public static void main(String[] args) {
        if (!"Hello, Java!".equals(new G().greet("Java"))) throw new AssertionError("private interface method");
        System.out.println("JLS.9.4.PRIVATE_INTERFACE_METHODS passed");
    }
}
