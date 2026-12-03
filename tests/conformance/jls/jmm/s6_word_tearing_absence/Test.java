import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        final int N = 8;
        final byte[] bytes = new byte[N];
        final boolean[] bools = new boolean[N];
        Thread[] threads = new Thread[N];
        for (int i = 0; i < N; i++) {
            final int idx = i;
            threads[i] = new Thread(() -> {
                for (int r = 0; r < 5000; r++) {
                    byte v = (byte) ((idx + 1) * 10 + (r & 7));
                    bytes[idx] = v;
                    bools[idx] = (idx & 1) == 0;
                    if (bytes[idx] != v || bools[idx] != ((idx & 1) == 0)) {
                        throw new AssertionError("word tearing detected at index " + idx);
                    }
                }
            });
            threads[i].start();
        }
        for (Thread t : threads) {
            t.join(10000);
        }
        for (int i = 0; i < N; i++) {
            Checks.assertEquals(bytes[i], (byte) ((i + 1) * 10 + (4999 & 7)), "final byte " + i);
            Checks.assertEquals(bools[i], (i & 1) == 0, "final bool " + i);
        }
        System.out.println("JLS.17.6.WORD_TEARING_ABSENCE passed");
    }
}
