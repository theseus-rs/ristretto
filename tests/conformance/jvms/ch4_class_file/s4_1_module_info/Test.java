import support.*;
import java.io.ByteArrayOutputStream;
import java.lang.module.ModuleDescriptor;
import java.nio.ByteBuffer;
public class Test {
    static byte[] buildModuleInfo(String modName) {
        ClassBuilder cb = ClassBuilder.of("module-info").majorVersion(53)
            .access(ClassBuilder.ACC_MODULE).superClass(null);
        ByteArrayOutputStream mod = new ByteArrayOutputStream();
        ClassBuilder.writeU2(mod, cb.cp().module(modName));
        ClassBuilder.writeU2(mod, 0); // module_flags
        ClassBuilder.writeU2(mod, 0); // module_version_index
        ClassBuilder.writeU2(mod, 1); // requires_count
        ClassBuilder.writeU2(mod, cb.cp().module("java.base"));
        ClassBuilder.writeU2(mod, 0x8000); // ACC_MANDATED
        ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 0); // exports
        ClassBuilder.writeU2(mod, 0); // opens
        ClassBuilder.writeU2(mod, 0); // uses
        ClassBuilder.writeU2(mod, 0); // provides
        cb.withAttribute("Module", mod.toByteArray());
        return cb.build();
    }
    public static void main(String[] args) {
        byte[] bytes = buildModuleInfo("com.example.mod");
        ModuleDescriptor md = ModuleDescriptor.read(ByteBuffer.wrap(bytes));
        if (!"com.example.mod".equals(md.name())) throw new AssertionError("name: " + md.name());
        // Defining module-info as an ordinary class must be rejected.
        try {
            new MemoryLoader().define("module-info", bytes);
            throw new AssertionError("ACC_MODULE class should not defineClass");
        } catch (NoClassDefFoundError | ClassFormatError expected) {}
        System.out.println("JVMS.4.1.MODULE_INFO passed");
    }
}
