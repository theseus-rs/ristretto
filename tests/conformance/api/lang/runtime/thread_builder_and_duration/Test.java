import java.time.Duration;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    public static void main(String[] args) throws Exception {
        AtomicInteger counter = new AtomicInteger();

        Thread.Builder.OfPlatform pBuilder = Thread.ofPlatform().name("plat-", 10).daemon(true);
        Thread p1 = pBuilder.start(() -> {
            try {
                Thread.sleep(Duration.ofMillis(15));
                counter.addAndGet(1);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        });
        Thread p2 = pBuilder.unstarted(() -> counter.addAndGet(2));
        p2.start();
        boolean p1Done = p1.join(Duration.ofSeconds(5));
        boolean p2Done = p2.join(Duration.ofSeconds(5));
        System.out.println("PLAT:" + p1.getName() + "," + p2.getName() + "|DAEMON:" + p1.isDaemon() + "|JOIN:" + p1Done + "," + p2Done);

        Thread.Builder.OfVirtual vBuilder = Thread.ofVirtual().name("virt-", 1);
        Thread v1 = vBuilder.start(() -> {
            try {
                Thread.sleep(Duration.ofMillis(10));
                counter.addAndGet(10);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        });
        boolean v1Done = v1.join(Duration.ofSeconds(5));
        System.out.println("VIRT:" + v1.getName() + "|IS_VIRT:" + v1.isVirtual() + "|JOIN:" + v1Done);
        System.out.println("COUNTER:" + counter.get());
    }
}
