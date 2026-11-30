import support.*;
import java.io.ByteArrayOutputStream;
import java.lang.module.ModuleDescriptor;
import java.nio.ByteBuffer;
public class Test {
    public static void main(String[] args) {
        ClassBuilder cb = ClassBuilder.of("module-info").majorVersion(53)
            .access(ClassBuilder.ACC_MODULE).superClass(null);
        ByteArrayOutputStream mod = new ByteArrayOutputStream();
        ClassBuilder.writeU2(mod, cb.cp().module("my.open.mod"));
        ClassBuilder.writeU2(mod, 0x0020); // ACC_OPEN
        ClassBuilder.writeU2(mod, cb.cp().utf8("2.5.0"));
        ClassBuilder.writeU2(mod, 1);
        ClassBuilder.writeU2(mod, cb.cp().module("java.base")); ClassBuilder.writeU2(mod, 0x8000); ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0);
        cb.withAttribute("Module", mod.toByteArray());
        ModuleDescriptor md = ModuleDescriptor.read(ByteBuffer.wrap(cb.build()));
        if (!"my.open.mod".equals(md.name()) || !md.isOpen() || !"2.5.0".equals(md.rawVersion().orElse(""))) {
            throw new AssertionError("Module attribute mismatch");
        }
        System.out.println("JVMS.4.7.25 passed");
    }
}
