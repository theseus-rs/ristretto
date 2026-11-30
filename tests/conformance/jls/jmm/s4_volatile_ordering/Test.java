public class Test {
    static int data = 0;
    static volatile boolean ready = false;
    public static void main(String[] args) throws Exception {
        for (int iter = 1; iter <= 200; iter++) {
            data = 0; ready = false;
            final int val = iter;
            Thread writer = new Thread(new Runnable() {
                public void run() { data = val; ready = true; }
            });
            writer.start();
            while (!ready) { Thread.yield(); }
            if (data != val) throw new AssertionError("stale plain read after volatile ready: " + data + " != " + val);
            writer.join();
        }
        System.out.println("JLS.17.4.VOLATILE_ORDERING passed");
    }
}
