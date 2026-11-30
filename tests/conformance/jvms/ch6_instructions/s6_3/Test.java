public class Test {
    static int loop(int n) { return loop(n + 1); }
    public static void main(String[] args) {
        try {
            loop(0);
            throw new AssertionError("expected VirtualMachineError");
        } catch (VirtualMachineError expected) {}
        System.out.println("JVMS.6.3 passed");
    }
}
