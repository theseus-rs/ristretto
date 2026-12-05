import java.lang.management.ManagementFactory;
import java.util.List;

public class Test {
    public static void main(String[] args) {
        List<String> inputArgs = ManagementFactory.getRuntimeMXBean().getInputArguments();
        System.out.println("nonNull=" + (inputArgs != null));
        System.out.println("hasEa=" + inputArgs.contains("-ea"));
        System.out.println("hasProp=" + inputArgs.contains("-Dconformance.runtime.arg=verified"));
    }
}
