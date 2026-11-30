import support.*;
import java.io.ByteArrayOutputStream;
import java.lang.module.InvalidModuleDescriptorException;
import java.lang.module.ModuleDescriptor;
import java.nio.ByteBuffer;
public class Test {
    public static void main(String[] args) {
        // CONSTANT_Module in ordinary (non-ACC_MODULE) class must be rejected.
        ClassBuilder bad = ClassBuilder.of("ModConstInClass").majorVersion(53);
        bad.cp().module("illegal.mod");
        try {
            new MemoryLoader().define("ModConstInClass", bad.build());
            throw new AssertionError("CONSTANT_Module in non-module class accepted");
        } catch (ClassFormatError expected) {}
        // Valid CONSTANT_Module in module-info
        ClassBuilder ok = ClassBuilder.of("module-info").majorVersion(53)
            .access(ClassBuilder.ACC_MODULE).superClass(null);
        ByteArrayOutputStream mod = new ByteArrayOutputStream();
        ClassBuilder.writeU2(mod, ok.cp().module("valid.mod"));
        ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 1); ClassBuilder.writeU2(mod, ok.cp().module("java.base")); ClassBuilder.writeU2(mod, 0x8000); ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0);
        ok.withAttribute("Module", mod.toByteArray());
        if (!"valid.mod".equals(ModuleDescriptor.read(ByteBuffer.wrap(ok.build())).name())) throw new AssertionError();
        System.out.println("JVMS.4.4.11 passed");
    }
}
