import support.*;
import java.io.ByteArrayOutputStream;
import java.lang.module.ModuleDescriptor;
import java.nio.ByteBuffer;
public class Test {
    public static void main(String[] args) {
        ClassBuilder cb = ClassBuilder.of("module-info").majorVersion(53)
            .access(ClassBuilder.ACC_MODULE).superClass(null);
        ByteArrayOutputStream mod = new ByteArrayOutputStream();
        ClassBuilder.writeU2(mod, cb.cp().module("app.mod"));
        ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 1); ClassBuilder.writeU2(mod, cb.cp().module("java.base")); ClassBuilder.writeU2(mod, 0x8000); ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0);
        cb.withAttribute("Module", mod.toByteArray());
        cb.withAttribute("ModuleMainClass", ClassBuilder.u2Bytes(cb.cp().classInfo("app/Main")));
        ModuleDescriptor md = ModuleDescriptor.read(ByteBuffer.wrap(cb.build()));
        if (!"app.Main".equals(md.mainClass().orElse(""))) throw new AssertionError("ModuleMainClass mismatch");
        System.out.println("JVMS.4.7.27 passed");
    }
}
