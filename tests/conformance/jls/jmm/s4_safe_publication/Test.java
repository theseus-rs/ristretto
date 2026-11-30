public class Test {
    static class Holder {
        static final int[] DATA = new int[]{1, 2, 3, 4, 5};
    }
    public static void main(String[] args) throws Exception {
        final boolean[] ok = new boolean[4];
        Thread[] ts = new Thread[4];
        for (int i = 0; i < 4; i++) {
            final int idx = i;
            ts[i] = new Thread(new Runnable() {
                public void run() {
                    int sum = 0;
                    for (int x : Holder.DATA) sum += x;
                    ok[idx] = (sum == 15);
                }
            });
            ts[i].start();
        }
        for (int i = 0; i < 4; i++) {
            ts[i].join();
            if (!ok[i]) throw new AssertionError("clinit safe publication failed on thread " + i);
        }
        System.out.println("JLS.17.4.SAFE_PUBLICATION passed");
    }
}
