public class Test {
    public static void main(String[] args) throws Exception {
        String mode = args.length > 0 ? args[0] : "NORMAL";
        switch (mode) {
            case "NORMAL":
                normalExit();
                break;
            case "EXIT":
                orderlyExit();
                break;
            case "HALT":
                haltExit();
                break;
            default:
                throw new IllegalArgumentException("Unknown mode: " + mode);
        }
    }

    static void normalExit() {
        Runtime.getRuntime().addShutdownHook(new Thread(() -> System.out.println("normal-hook")));
        Thread worker = new Thread(() -> System.out.println("normal-worker"));
        worker.start();
    }

    static void orderlyExit() {
        Runtime.getRuntime().addShutdownHook(new Thread(() -> {
            try {
                Thread.sleep(20);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
            System.out.println("exit-hook");
        }));
        System.out.println("before-exit");
        System.exit(0);
        System.out.println("unreachable-after-exit");
    }

    static void haltExit() {
        Runtime.getRuntime().addShutdownHook(new Thread(() -> System.out.println("unreachable-halt-hook")));
        Thread sleeper = new Thread(() -> {
            try {
                Thread.sleep(200);
                System.out.println("unreachable-worker-after-halt");
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        });
        sleeper.start();
        System.out.println("before-halt");
        Runtime.getRuntime().halt(0);
        System.out.println("unreachable-after-halt");
    }
}
