import java.lang.management.CompilationMXBean;
import java.lang.management.ManagementFactory;

public class Test {
    public static void main(String[] args) {
        CompilationMXBean comp = ManagementFactory.getCompilationMXBean();
        System.out.println("COMP_OBJECT_NAME:" + (comp == null ? "none" : comp.getObjectName().toString()));
    }
}
