public class Test {
    public static void main(String[] args) {
        Runtime.getRuntime().addShutdownHook(new Thread(new Runnable() {
            public void run() { System.out.println("unreachable-halt-hook"); }
        }));
        Thread sleeper = new Thread(new Runnable() {
            public void run() {
                try {
                    Thread.sleep(200);
                    System.out.println("unreachable-worker-after-halt");
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
            }
        });
        sleeper.start();
        System.out.println("before-halt");
        Runtime.getRuntime().halt(0);
        System.out.println("unreachable-after-halt");
    }
}
