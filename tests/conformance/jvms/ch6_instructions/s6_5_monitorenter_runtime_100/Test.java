public class Test {
    public static void main(String[] args) {
        Object lock = null;
        try {
            synchronized (lock) { throw new AssertionError("entered null monitor"); }
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.MONITORENTER.RUNTIME-100 passed");
    }
}
