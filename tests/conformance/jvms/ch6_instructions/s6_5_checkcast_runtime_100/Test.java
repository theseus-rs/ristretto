public class Test {
    public static void main(String[] args) {
        Object x = Integer.valueOf(7);
        try {
            String s = (String) x;
            throw new AssertionError("incompatible cast: " + s);
        } catch (ClassCastException expected) {}
        System.out.println("JVMS.6.5.CHECKCAST.RUNTIME-100 passed");
    }
}
