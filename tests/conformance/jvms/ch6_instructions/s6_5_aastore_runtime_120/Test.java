public class Test {
    public static void main(String[] args) {
        Object[] arr = new String[2];
        try {
            arr[0] = Integer.valueOf(42);
            throw new AssertionError("expected ArrayStoreException");
        } catch (ArrayStoreException expected) {}
        System.out.println("JVMS.6.5.AASTORE.RUNTIME-120 passed");
    }
}
