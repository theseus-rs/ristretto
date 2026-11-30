public class Test {
    public static void main(String[] args) {
        try {
            char[] a = new char[2]; char x = a[-1];
            throw new AssertionError("expected ArrayIndexOutOfBoundsException");
        } catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("JVMS.6.5.CALOAD.RUNTIME-110 passed");
    }
}
