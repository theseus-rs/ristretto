public class Test {
    public static void main(String[] args) throws Exception {
        Thread worker = new Thread(new Runnable() {
            @Override
            public void run() {
                System.out.println("WORKER_EXITING");
                System.out.flush();
                System.exit(42);
            }
        });
        worker.start();
        worker.join();
        // Must never be reached once System.exit(42) is invoked on the worker thread.
        System.out.println("MAIN_RESUMED_UNEXPECTEDLY");
        System.out.flush();
    }
}
