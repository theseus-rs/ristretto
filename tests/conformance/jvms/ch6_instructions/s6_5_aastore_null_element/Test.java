public class Test {
    public static void main(String[] args) {
        Object[] arr = new String[]{"a", "b"};
        arr[0] = null;
        if (arr[0] != null || !"b".equals(arr[1])) throw new AssertionError("null aastore");
        System.out.println("JVMS.6.5.AASTORE.NULL_ELEMENT passed");
    }
}
