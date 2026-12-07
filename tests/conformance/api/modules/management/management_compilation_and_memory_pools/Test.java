import java.lang.management.CompilationMXBean;
import java.lang.management.ManagementFactory;
import java.lang.management.MemoryPoolMXBean;
import java.lang.management.MemoryType;
import java.lang.management.MemoryUsage;
import java.util.List;

public class Test {
    public static void main(String[] args) {
        CompilationMXBean comp = ManagementFactory.getCompilationMXBean();
        boolean compOk = (comp == null) || (comp.getObjectName() != null && comp.getName() != null && !comp.getName().isEmpty());
        System.out.println("COMP_OK:" + compOk);

        List<MemoryPoolMXBean> pools = ManagementFactory.getMemoryPoolMXBeans();
        int heapCount = 0;
        int nonHeapCount = 0;
        boolean usagesOk = true;
        for (MemoryPoolMXBean pool : pools) {
            if (pool.getObjectName() == null || pool.getName() == null) {
                usagesOk = false;
            }
            MemoryUsage u = pool.getUsage();
            if (u == null || u.getUsed() < 0 || u.getCommitted() < 0) {
                usagesOk = false;
            }
            if (pool.getType() == MemoryType.HEAP) heapCount++;
            else if (pool.getType() == MemoryType.NON_HEAP) nonHeapCount++;
        }
        System.out.println("POOLS_OK:" + (heapCount >= 1 && nonHeapCount >= 1 && usagesOk));
    }
}
