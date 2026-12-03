import java.lang.management.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        RuntimeMXBean rt = ManagementFactory.getRuntimeMXBean();
        Checks.assertTrue(rt != null, "RuntimeMXBean non-null");
        Checks.assertTrue(rt.getName() != null && !rt.getName().isEmpty(), "RuntimeMXBean name");
        Checks.assertTrue(rt.getVmName() != null && !rt.getVmName().isEmpty(), "VM name");
        Checks.assertTrue(rt.getSpecVersion() != null && !rt.getSpecVersion().isEmpty(), "spec version");
        Checks.assertTrue(rt.getUptime() >= 0L, "uptime >= 0");
        Checks.assertTrue(rt.getStartTime() > 0L, "startTime > 0");
        Checks.assertTrue(rt.getSystemProperties().containsKey("java.version"), "system properties");

        OperatingSystemMXBean os = ManagementFactory.getOperatingSystemMXBean();
        Checks.assertTrue(os != null, "OperatingSystemMXBean non-null");
        Checks.assertTrue(os.getName() != null && !os.getName().isEmpty(), "OS name");
        Checks.assertTrue(os.getArch() != null && !os.getArch().isEmpty(), "OS arch");
        Checks.assertTrue(os.getAvailableProcessors() >= 1, "availableProcessors >= 1");

        ClassLoadingMXBean cl = ManagementFactory.getClassLoadingMXBean();
        Checks.assertTrue(cl != null, "ClassLoadingMXBean non-null");
        Checks.assertTrue(cl.getLoadedClassCount() >= 0, "loadedClassCount >= 0");
        Checks.assertTrue(cl.getTotalLoadedClassCount() >= cl.getLoadedClassCount(), "total >= loaded");
        Checks.assertTrue(cl.getUnloadedClassCount() >= 0L, "unloaded >= 0");

        System.out.println("API.MODULES.MANAGEMENT_RUNTIME_OS passed");
    }
}
