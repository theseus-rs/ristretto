public class Test {
    public static void main(String[] args) {
        StackTraceElement top = new Throwable().getStackTrace()[0];
        if (top.getLineNumber() != 3) {
            throw new AssertionError("LineNumberTable attribute: " + top.getLineNumber());
        }
        System.out.println("JVMS.4.7.12 passed");
    }
}
