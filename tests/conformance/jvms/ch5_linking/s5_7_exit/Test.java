public class Test {
    public static void main(String[] args) {
        Runtime.getRuntime().addShutdownHook(new Thread(new Runnable() {
            public void run() {
                try { Thread.sleep(20); } catch (InterruptedException e) { Thread.currentThread().interrupt(); }
                System.out.println("exit-hook");
            }
        }));
        System.out.println("before-exit");
        System.exit(0);
        System.out.println("unreachable-after-exit");
    }
}
