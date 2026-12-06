public class Test {
    static final class Box {
        int a;
        int b;
        Box(int a, int b) {
            this.a = a;
            this.b = b;
        }
    }

    private static Box escaped;

    private static int nonEscaping(int x) {
        Box b = new Box(x, x + 3);
        synchronized (b) {
            b.a += b.b;
        }
        return b.a;
    }

    private static int conditionalEscape(int x, boolean doEscape) {
        Box b = new Box(x, x * 2);
        if (doEscape) {
            escaped = b;
        }
        return b.a + b.b;
    }

    private static boolean distinctIdentity(int x) {
        Box b1 = new Box(x, 1);
        Box b2 = new Box(x, 1);
        return b1 != b2 && System.identityHashCode(b1) == System.identityHashCode(b1);
    }

    public static void main(String[] args) {
        int sum = 0;
        int escSum = 0;
        int idOk = 0;
        for (int i = 0; i < 5000; i++) {
            sum += nonEscaping(i & 63);
            boolean doEsc = (i == 4500);
            escSum += conditionalEscape(i & 63, doEsc);
            if (distinctIdentity(i)) {
                idOk++;
            }
        }
        System.out.println("NON_ESC:" + sum);
        System.out.println("ESC_SUM:" + escSum + " ESC_OBJ:" + escaped.a + "," + escaped.b);
        System.out.println("ID_OK:" + idOk);
    }
}
