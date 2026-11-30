public final class Test {
    private static final Object[] ROOTS = new Object[256];
    private static volatile long VOLATILE_STATIC = 0L;

    private static final class Node {
        final int value;
        final Node next;
        volatile int vol;

        Node(int value, Node next) {
            this.value = value;
            this.next = next;
            this.vol = value ^ 0x55;
        }

        int readVolatile() {
            return this.vol;
        }

        void writeVolatile(int v) {
            this.vol = v;
        }
    }

    private static final class Box {
        Node head;

        int checkAndSum(int expected) {
            if (head == null) {
                throw new IllegalStateException("empty box");
            }
            int sum = 0;
            for (Node p = head; p != null; p = p.next) {
                sum += p.value;
            }
            if (sum != expected) {
                throw new AssertionError("bad sum: " + sum);
            }
            return sum;
        }
    }

    private static int helperThrowIfNeg(int x) {
        if (x < 0) {
            throw new IllegalArgumentException("neg");
        }
        return x * 3 + 1;
    }

    private static int outerHelper(Box b, int x) {
        if (x == -99) {
            return b.checkAndSum(0);
        }
        return helperThrowIfNeg(x);
    }

    public static long runTlabAndShadowFrameStress() {
        long total = 0;
        for (int iter = 0; iter < 4000; iter++) {
            int mark = iter & 63;
            Node head = null;
            for (int n = 0; n < 16; n++) {
                head = new Node(mark + n, head);
            }
            byte[] payload = new byte[256];
            payload[0] = (byte) mark;
            payload[255] = (byte) mark;
            ROOTS[iter & 255] = head;
            ROOTS[(iter + 1) & 255] = payload;

            Box box = new Box();
            box.head = head;
            int sum = box.checkAndSum(16 * mark + 120);
            head.writeVolatile(sum);
            VOLATILE_STATIC = head.readVolatile();
            if (VOLATILE_STATIC != sum) {
                throw new AssertionError("volatile mismatch");
            }
            byte[] check = (byte[]) ROOTS[(iter + 1) & 255];
            if (check[0] != (byte) mark || check[255] != (byte) mark) {
                throw new AssertionError("byte array corruption");
            }
            total += sum;
        }
        return total;
    }

    public static int runInlinedExceptionPropagation() {
        int caught = 0;
        Box empty = new Box();
        for (int i = 0; i < 64; i++) {
            Node anchor = new Node(i, null);
            try {
                outerHelper(empty, -1);
            } catch (IllegalArgumentException e) {
                if (anchor.value == i) {
                    caught += 1;
                }
            }
            try {
                outerHelper(empty, -99);
            } catch (IllegalStateException e) {
                if (anchor.value == i) {
                    caught += 10;
                }
            }
            try {
                Box nullBox = null;
                nullBox.checkAndSum(0);
            } catch (NullPointerException e) {
                if (anchor.value == i) {
                    caught += 100;
                }
            }
        }
        return caught;
    }

    public static int runArrayStoreChecks() {
        String[] strings = new String[4];
        Object[] asObjects = strings;
        int caught = 0;
        for (int i = 0; i < 32; i++) {
            asObjects[0] = "ok";
            asObjects[1] = null;
            try {
                asObjects[2] = new Node(i, null);
            } catch (ArrayStoreException e) {
                caught++;
            }
        }
        if (!"ok".equals(strings[0]) || strings[1] != null) {
            throw new AssertionError("array contents corrupted");
        }
        return caught;
    }
}
