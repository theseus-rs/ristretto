public class Test {
    interface A { default String id() { return "A"; } }
    interface B extends A { default String id() { return "B"; } }
    static class C implements A, B {}
    public static void main(String[] args) {
        if (!"B".equals(new C().id())) throw new AssertionError("maximally specific default");
        System.out.println("JVMS.5.4.6 passed");
    }
}
