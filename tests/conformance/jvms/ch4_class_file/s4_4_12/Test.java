import support.*;
import java.io.ByteArrayOutputStream;
import java.lang.module.ModuleDescriptor;
import java.nio.ByteBuffer;
public class Test {
    public static void main(String[] args) {
        // CONSTANT_Package in ordinary class must be rejected.
        ClassBuilder bad = ClassBuilder.of("PkgConstInClass").majorVersion(53);
        bad.cp().packageInfo("p/q");
        try {
            new MemoryLoader().define("PkgConstInClass", bad.build());
            throw new AssertionError("CONSTANT_Package in non-module class accepted");
        } catch (ClassFormatError expected) {}
        // Valid CONSTANT_Package in module-info
        ClassBuilder ok = ClassBuilder.of("module-info").majorVersion(53)
            .access(ClassBuilder.ACC_MODULE).superClass(null);
        ByteArrayOutputStream mod = new ByteArrayOutputStream();
        ClassBuilder.writeU2(mod, ok.cp().module("pkg.mod"));
        ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 1); ClassBuilder.writeU2(mod, ok.cp().module("java.base")); ClassBuilder.writeU2(mod, 0x8000); ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 1); ClassBuilder.writeU2(mod, ok.cp().packageInfo("a/b")); ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0);
        ok.withAttribute("Module", mod.toByteArray());
        ModuleDescriptor md = ModuleDescriptor.read(ByteBuffer.wrap(ok.build()));
        if (!"a.b".equals(md.exports().iterator().next().source())) throw new AssertionError();
        System.out.println("JVMS.4.4.12 passed");
    }
}
