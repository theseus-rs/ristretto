public class Test {
    public static void main(String[] args) {
        try {
            byte[] huge = new byte[32 * 1024 * 1024];
            throw new AssertionError("allocated heap array beyond -Xmx16m: " + huge.length);
        } catch (OutOfMemoryError expected) {}
        System.out.println("JVMS.2.5.3 passed");
    }
}
