public class Test {
    public static void main(String[] args) {
        if (Object.class.getClassLoader() != null || String.class.getClassLoader() != null) {
            throw new AssertionError("bootstrap class loader not null");
        }
        System.out.println("JVMS.5.3.1 passed");
    }
}
