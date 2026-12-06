import java.lang.management.ManagementFactory;
import java.lang.management.ThreadInfo;
import java.lang.management.ThreadMXBean;
import javax.management.openmbean.CompositeData;

public class Test {
    public static void main(String[] args) throws Exception {
        ThreadMXBean tm = ManagementFactory.getThreadMXBean();
        long tid = Thread.currentThread().getId();
        ThreadInfo ti = tm.getThreadInfo(tid, 4);
        CompositeData cd = (CompositeData) ManagementFactory.getPlatformMBeanServer().invoke(
                tm.getObjectName(),
                "getThreadInfo",
                new Object[] { tid, 4 },
                new String[] { "long", "int" });
        ThreadInfo roundtrip = ThreadInfo.from(cd);
        System.out.println("TI_RT:" + (ti != null && roundtrip != null && ti.getThreadId() == roundtrip.getThreadId()
                && ti.getThreadName().equals(roundtrip.getThreadName())));
    }
}
