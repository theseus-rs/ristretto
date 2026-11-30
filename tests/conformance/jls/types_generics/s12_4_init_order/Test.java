public class Test {
    static StringBuilder order = new StringBuilder();
    static class Base {
        static { order.append("Bs"); }
        { order.append("Bi"); }
        Base() { order.append("Bc"); }
    }
    static class Sub extends Base {
        static { order.append("Ss"); }
        { order.append("Si"); }
        Sub() { order.append("Sc"); }
    }
    public static void main(String[] args) {
        new Sub();
        if (!"BsSsBiBcSiSc".equals(order.toString())) throw new AssertionError("order=" + order);
        System.out.println("JLS.12.4.INIT_ORDER passed");
    }
}
