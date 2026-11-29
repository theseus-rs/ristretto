public class Test {
    static class A { int x = 1; }
    static class B extends A { int x = 2; }
    public static void main(String[] args) {
        B b = new B();
        A a = b;
        if (b.x != 2 || a.x != 1) throw new AssertionError("field shadowing");
        System.out.println("JVMS.5.4.3.2 passed");
    }
}
