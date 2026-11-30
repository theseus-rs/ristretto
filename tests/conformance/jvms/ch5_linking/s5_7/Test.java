public class Test {
    public static void main(String[] args) {
        Runtime.getRuntime().addShutdownHook(new Thread(new Runnable() {
            public void run() { System.out.println("normal-hook"); }
        }));
        Thread worker = new Thread(new Runnable() {
            public void run() { System.out.println("normal-worker"); }
        });
        worker.start();
    }
}
