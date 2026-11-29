public class Test {
    interface Greeter { String greet(); }
    static class A implements Greeter { public String greet() { return "A"; } }
    static class B implements Greeter { public String greet() { return "B"; } }
    static String call(Greeter g) { return g.greet(); }
    public static void main(String[] args) {
        if (!"A".equals(call(new A())) || !"B".equals(call(new B()))) {
            throw new AssertionError("interface dispatch");
        }
        System.out.println("JVMS.2.11.8 passed");
    }
}
