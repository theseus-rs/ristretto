import java.lang.module.ModuleDescriptor;
public class Test {
    public static void main(String[] args) {
        Module base = Object.class.getModule();
        if (!base.isNamed() || !"java.base".equals(base.getName())) throw new AssertionError("java.base module");
        ModuleDescriptor desc = base.getDescriptor();
        if (desc == null || !desc.exports().stream().anyMatch(e -> "java.lang".equals(e.source()))) {
            throw new AssertionError("java.lang export");
        }
        System.out.println("JVMS.3.16 passed");
    }
}
