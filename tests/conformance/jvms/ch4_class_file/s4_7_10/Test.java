public class Test {
    public static void main(String[] args) {
        StackTraceElement top = new Throwable().getStackTrace()[0];
        if (!"Test.java".equals(top.getFileName())) {
            throw new AssertionError("SourceFile attribute: " + top.getFileName());
        }
        System.out.println("JVMS.4.7.10 passed");
    }
}
