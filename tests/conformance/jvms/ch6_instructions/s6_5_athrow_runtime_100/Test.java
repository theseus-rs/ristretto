public class Test {
    public static void main(String[] args) {
        RuntimeException ex = null;
        try {
            throw ex;
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.ATHROW.RUNTIME-100 passed");
    }
}
