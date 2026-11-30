public class Test {
    public static void main(String[] args) {
        try {
            throw new IllegalArgumentException("thrown");
        } catch (IllegalArgumentException e) {
            if (!"thrown".equals(e.getMessage())) throw new AssertionError();
        }
        System.out.println("JVMS.2.11.9 passed");
    }
}
