public class Test {
    public static void main(String[] args) {
        int neg = -1;
        char c = (char) neg;
        int widened = c;
        if (widened != 65535) throw new AssertionError("char zero-extension: " + widened);
        System.out.println("JVMS.2.11.1 passed");
    }
}
