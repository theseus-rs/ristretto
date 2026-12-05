import java.util.Map;
import jdk.vm.ci.services.Services;

public class Test {
    @SuppressWarnings("removal")
    public static void main(String[] args) {
        Map<String, String> saved = Services.getSavedProperties();
        String javaHome = Services.getSavedProperty("java.home");
        String vmName = Services.getSavedProperty("java.vm.name");
        String specVersion = Services.getSavedProperty("java.specification.version");
        String vmSpecVersion = Services.getSavedProperty("java.vm.specification.version");

        System.out.println("saved.nonEmpty=" + (saved != null && !saved.isEmpty()));
        System.out.println("java.home.nonEmpty=" + (javaHome != null && !javaHome.isEmpty()));
        System.out.println("java.vm.name.nonEmpty=" + (vmName != null && !vmName.isEmpty()));
        System.out.println("java.specification.version=" + specVersion);
        System.out.println("java.vm.specification.version=" + vmSpecVersion);

        boolean setSmUnsupported = false;
        try {
            System.setSecurityManager(null);
        } catch (UnsupportedOperationException expected) {
            setSmUnsupported = true;
        }
        System.out.println("setSecurityManager.unsupported=" + setSmUnsupported);
    }
}
