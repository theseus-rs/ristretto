public class Test {
    static volatile Throwable caught;
    public static void main(String[] args) throws Exception {
        Thread t = new Thread(new Runnable() {
            public void run() { throw new RuntimeException("uncaught"); }
        });
        if (t.getState() != Thread.State.NEW) throw new AssertionError("NEW");
        t.setDaemon(true);
        t.setUncaughtExceptionHandler(new Thread.UncaughtExceptionHandler() {
            public void uncaughtException(Thread th, Throwable e) { caught = e; }
        });
        t.start();
        t.join();
        if (t.getState() != Thread.State.TERMINATED || !t.isDaemon() || caught == null || !"uncaught".equals(caught.getMessage())) {
            throw new AssertionError("lifecycle/handler");
        }
        System.out.println("API.LANG.THREADS_LIFECYCLE passed");
    }
}
