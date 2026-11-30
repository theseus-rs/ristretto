import java.lang.module.ModuleDescriptor;
public class Test {
    public static void main(String[] args) {
        Module logging = ModuleLayer.boot().findModule("java.logging").orElseThrow(AssertionError::new);
        boolean requiresBase = logging.getDescriptor().requires().stream()
            .anyMatch(r -> "java.base".equals(r.name()));
        if (!requiresBase) throw new AssertionError("Module requires java.base");
        System.out.println("JVMS.4.7.25.REQUIRES passed");
    }
}
