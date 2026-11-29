public class Test {
    static int sparse(int k) {
        switch (k) {
            case -1000: return 1;
            case 1000: return 2;
            case 100000: return 3;
            default: return 0;
        }
    }
    public static void main(String[] args) {
        if (sparse(-1000) != 1 || sparse(1000) != 2 || sparse(100000) != 3 || sparse(5) != 0) {
            throw new AssertionError("lookupswitch");
        }
        System.out.println("JVMS.3.10 passed");
    }
}
