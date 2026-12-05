import java.lang.management.*;
import java.util.List;
import java.util.Map;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        // 1. MemoryPoolMXBean & peak/usage/collection invariants
        List<MemoryPoolMXBean> pools = ManagementFactory.getMemoryPoolMXBeans();
        Checks.assertTrue(pools != null && !pools.isEmpty(), "memory pools non-empty");
        boolean sawHeap = false;
        for (MemoryPoolMXBean pool : pools) {
            MemoryUsage usage = pool.getUsage();
            Checks.assertTrue(usage != null && usage.getUsed() >= 0L, "pool usage valid");
            Checks.assertTrue(usage.getCommitted() >= usage.getUsed(), "pool committed >= used");
            MemoryUsage peak = pool.getPeakUsage();
            Checks.assertTrue(peak != null && peak.getUsed() >= 0L, "pool peak usage valid");
            pool.resetPeakUsage();
            String[] mgrs = pool.getMemoryManagerNames();
            Checks.assertTrue(mgrs != null && mgrs.length >= 1, "pool has memory managers");
            if (pool.getType() == MemoryType.HEAP) {
                sawHeap = true;
            }
        }
        Checks.assertTrue(sawHeap, "at least one HEAP pool");

        // 2. Trigger GC and verify com.sun.management.GarbageCollectorMXBean.getLastGcInfo()
        byte[] trash = new byte[256 * 1024];
        Checks.assertTrue(trash.length > 0, "allocated array");
        trash = null;
        System.gc();

        List<GarbageCollectorMXBean> gcs = ManagementFactory.getGarbageCollectorMXBeans();
        Checks.assertTrue(gcs != null && !gcs.isEmpty(), "GC MXBeans non-empty");
        for (GarbageCollectorMXBean gc : gcs) {
            String[] poolNames = gc.getMemoryPoolNames();
            Checks.assertTrue(poolNames != null && poolNames.length >= 1, "GC pool names non-empty");
            Checks.assertTrue(gc.getCollectionCount() >= 0L, "GC count >= 0");
            Checks.assertTrue(gc.getCollectionTime() >= 0L, "GC time >= 0");
            if (gc instanceof com.sun.management.GarbageCollectorMXBean) {
                com.sun.management.GarbageCollectorMXBean extGc =
                    (com.sun.management.GarbageCollectorMXBean) gc;
                com.sun.management.GcInfo info = extGc.getLastGcInfo();
                if (info != null) {
                    Checks.assertTrue(info.getId() >= 1L, "GcInfo id >= 1");
                    Checks.assertTrue(info.getDuration() >= 0L, "GcInfo duration >= 0");
                    Map<String, MemoryUsage> before = info.getMemoryUsageBeforeGc();
                    Map<String, MemoryUsage> after = info.getMemoryUsageAfterGc();
                    Checks.assertTrue(before != null && !before.isEmpty(), "GcInfo before non-empty");
                    Checks.assertTrue(after != null && !after.isEmpty(), "GcInfo after non-empty");
                }
            }
        }

        // 3. com.sun.management.OperatingSystemMXBean
        OperatingSystemMXBean osBean = ManagementFactory.getOperatingSystemMXBean();
        if (osBean instanceof com.sun.management.OperatingSystemMXBean) {
            com.sun.management.OperatingSystemMXBean sunOs =
                (com.sun.management.OperatingSystemMXBean) osBean;
            long totalPhys = sunOs.getTotalPhysicalMemorySize();
            long freePhys = sunOs.getFreePhysicalMemorySize();
            Checks.assertTrue(totalPhys > 0L, "total physical memory > 0");
            Checks.assertTrue(freePhys >= 0L && freePhys <= totalPhys, "free physical memory in range");
            Checks.assertTrue(sunOs.getTotalSwapSpaceSize() >= 0L, "total swap >= 0");
            Checks.assertTrue(sunOs.getFreeSwapSpaceSize() >= 0L, "free swap >= 0");
            Checks.assertTrue(sunOs.getCommittedVirtualMemorySize() >= -1L, "committed virtual memory >= -1");
            Checks.assertTrue(sunOs.getProcessCpuTime() >= 0L, "process CPU time >= 0");
            double sysLoad = sunOs.getSystemCpuLoad();
            double procLoad = sunOs.getProcessCpuLoad();
            Checks.assertTrue(sysLoad == -1.0 || (sysLoad >= 0.0 && sysLoad <= 1.0), "system CPU load valid");
            Checks.assertTrue(procLoad == -1.0 || (procLoad >= 0.0 && procLoad <= 1.0), "process CPU load valid");
        }

        // 4. ThreadMXBean allocated memory & CPU time
        ThreadMXBean tm = ManagementFactory.getThreadMXBean();
        long selfId = Thread.currentThread().getId();
        if (tm.isCurrentThreadCpuTimeSupported()) {
            Checks.assertTrue(tm.getCurrentThreadCpuTime() >= 0L, "current thread CPU time >= 0");
            Checks.assertTrue(tm.getCurrentThreadUserTime() >= 0L, "current thread user CPU time >= 0");
        }
        if (tm instanceof com.sun.management.ThreadMXBean) {
            com.sun.management.ThreadMXBean sunTm = (com.sun.management.ThreadMXBean) tm;
            if (sunTm.isThreadAllocatedMemorySupported()) {
                long alloc = sunTm.getThreadAllocatedBytes(selfId);
                Checks.assertTrue(alloc >= 0L, "thread allocated bytes >= 0");
                long[] batch = sunTm.getThreadAllocatedBytes(new long[] { selfId, 999_999_999L });
                Checks.assertEquals(batch.length, 2, "batch allocated bytes length");
                Checks.assertTrue(batch[0] >= 0L, "batch[0] >= 0");
                Checks.assertEquals(batch[1], -1L, "unknown thread returns -1");
            }
        }
        tm.resetPeakThreadCount();
        Checks.assertTrue(tm.getPeakThreadCount() >= tm.getThreadCount(), "peak >= live after reset");

        // 5. HotSpotDiagnosticMXBean VM options
        com.sun.management.HotSpotDiagnosticMXBean diag =
            ManagementFactory.getPlatformMXBean(com.sun.management.HotSpotDiagnosticMXBean.class);
        Checks.assertTrue(diag != null, "HotSpotDiagnosticMXBean non-null");
        List<com.sun.management.VMOption> opts = diag.getDiagnosticOptions();
        Checks.assertTrue(opts != null && !opts.isEmpty(), "diagnostic options non-empty");
        com.sun.management.VMOption opt = diag.getVMOption("HeapDumpOnOutOfMemoryError");
        Checks.assertTrue(opt != null, "HeapDumpOnOutOfMemoryError present");
        String original = opt.getValue();
        String toggled = "true".equals(original) ? "false" : "true";
        diag.setVMOption("HeapDumpOnOutOfMemoryError", toggled);
        Checks.assertEquals(diag.getVMOption("HeapDumpOnOutOfMemoryError").getValue(), toggled, "VMOption updated");
        diag.setVMOption("HeapDumpOnOutOfMemoryError", original);
        Checks.assertEquals(diag.getVMOption("HeapDumpOnOutOfMemoryError").getValue(), original, "VMOption restored");

        boolean threwUnknown = false;
        try {
            diag.getVMOption("DefinitelyNonExistentRistrettoOption");
        } catch (IllegalArgumentException expected) {
            threwUnknown = true;
        }
        Checks.assertTrue(threwUnknown, "unknown VMOption throws IllegalArgumentException");

        // 6. ClassLoadingMXBean & CompilationMXBean
        ClassLoadingMXBean cl = ManagementFactory.getClassLoadingMXBean();
        Checks.assertTrue(cl.getLoadedClassCount() > 0, "loadedClassCount > 0");
        Checks.assertTrue(cl.getTotalLoadedClassCount() >= cl.getLoadedClassCount(), "total >= loaded");

        CompilationMXBean comp = ManagementFactory.getCompilationMXBean();
        if (comp != null) {
            Checks.assertTrue(comp.getName() != null && !comp.getName().isEmpty(), "compiler name non-empty");
            if (comp.isCompilationTimeMonitoringSupported()) {
                Checks.assertTrue(comp.getTotalCompilationTime() >= 0L, "compile time >= 0");
            }
        }

        System.out.println("API.MODULES.MANAGEMENT_MXBEANS_EXTENDED passed");
    }
}
