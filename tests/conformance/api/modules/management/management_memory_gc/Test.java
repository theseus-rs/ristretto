import java.lang.management.*;
import java.util.List;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        MemoryMXBean mem = ManagementFactory.getMemoryMXBean();
        Checks.assertTrue(mem != null, "MemoryMXBean non-null");
        MemoryUsage heap = mem.getHeapMemoryUsage();
        Checks.assertTrue(heap != null, "heap usage non-null");
        Checks.assertTrue(heap.getUsed() >= 0L, "heap used >= 0");
        Checks.assertTrue(heap.getCommitted() >= heap.getUsed(), "heap committed >= used");
        Checks.assertTrue(heap.getMax() == -1L || heap.getMax() >= heap.getCommitted(), "heap max >= committed or -1");

        MemoryUsage nonHeap = mem.getNonHeapMemoryUsage();
        Checks.assertTrue(nonHeap != null && nonHeap.getUsed() >= 0L, "non-heap usage valid");

        List<MemoryPoolMXBean> pools = ManagementFactory.getMemoryPoolMXBeans();
        Checks.assertTrue(pools != null, "pools list non-null");
        for (MemoryPoolMXBean pool : pools) {
            Checks.assertTrue(pool.getName() != null && !pool.getName().isEmpty(), "pool name");
        }

        List<GarbageCollectorMXBean> gcs = ManagementFactory.getGarbageCollectorMXBeans();
        Checks.assertTrue(gcs != null, "gc beans list non-null");
        for (GarbageCollectorMXBean gc : gcs) {
            Checks.assertTrue(gc.getName() != null && !gc.getName().isEmpty(), "gc name");
            Checks.assertTrue(gc.getCollectionCount() >= -1L, "gc count >= -1");
        }

        System.out.println("API.MODULES.MANAGEMENT_MEMORY_GC passed");
    }
}
