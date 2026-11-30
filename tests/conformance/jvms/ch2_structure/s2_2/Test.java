public class Test {
    public static void main(String[] args) {
        int a = 300;
        byte b = (byte) a;
        int c = b;
        if (b != 44 || c != 44) throw new AssertionError("narrowing failed: " + b);
        int neg = 255;
        if ((byte) neg != -1) throw new AssertionError("sign wrap failed");
        System.out.println("JVMS.2.2 passed");
    }
}
