public class Test {
    int x = 1;
    public static void main(String[] args) {
        Test t = null;
        try {
            int v = t.x;
            throw new AssertionError("null getfield: " + v);
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.GETFIELD.RUNTIME-100 passed");
    }
}
