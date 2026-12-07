import java.lang.management.ClassLoadingMXBean;
import java.lang.management.ManagementFactory;

public class Test {
    public static void main(String[] args) {
        ClassLoadingMXBean cl = ManagementFactory.getClassLoadingMXBean();
        int loaded = cl.getLoadedClassCount();
        long total = cl.getTotalLoadedClassCount();
        System.out.println("CL_REALISTIC:" + (loaded >= 50 && total >= loaded));
    }
}
