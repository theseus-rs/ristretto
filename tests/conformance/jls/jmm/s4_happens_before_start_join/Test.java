public class Test {
    static int shared = 0;
    public static void main(String[] args) throws Exception {
        shared = 10;
        Thread t = new Thread(new Runnable() {
            public void run() {
                if (shared != 10) throw new AssertionError("start visibility: " + shared);
                shared = 42;
            }
        });
        t.start();
        t.join();
        if (shared != 42) throw new AssertionError("join visibility: " + shared);
        System.out.println("JLS.17.4.HAPPENS_BEFORE_START_JOIN passed");
    }
}
