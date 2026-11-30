public class Test {
    static int dense(int k) {
        switch (k) {
            case 0: return 10;
            case 1: return 20;
            case 2: return 30;
            default: return -1;
        }
    }
    public static void main(String[] args) {
        if (dense(0) != 10 || dense(1) != 20 || dense(2) != 30 || dense(99) != -1) {
            throw new AssertionError("tableswitch");
        }
        System.out.println("JVMS.2.11.7 passed");
    }
}
