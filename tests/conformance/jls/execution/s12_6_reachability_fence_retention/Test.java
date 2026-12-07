import java.lang.ref.Reference;
import java.lang.ref.WeakReference;
import java.util.concurrent.atomic.AtomicBoolean;

public class Test {
    private static int exerciseFence(AtomicBoolean clearedDuringFence) throws Exception {
        Object guarded = new Object();
        WeakReference<Object> weak = new WeakReference<>(guarded);
        int acc = 0;
        for (int i = 0; i < 20; i++) {
            byte[] junk = new byte[32768];
            acc += junk.length;
            if (i == 5 || i == 15) {
                System.gc();
                Thread.sleep(10);
                if (weak.get() == null) {
                    clearedDuringFence.set(true);
                }
            }
        }
        Reference.reachabilityFence(guarded);
        return acc;
    }

    public static void main(String[] args) throws Exception {
        AtomicBoolean clearedDuringFence = new AtomicBoolean(false);
        int sum = exerciseFence(clearedDuringFence);
        if (sum <= 0) {
            throw new AssertionError("unexpected sum");
        }
        System.out.println("CLEARED_DURING_FENCE:" + clearedDuringFence.get());
    }
}
