import support.*;
import java.io.ByteArrayOutputStream;
import java.lang.module.InvalidModuleDescriptorException;
import java.lang.module.ModuleDescriptor;
import java.nio.ByteBuffer;
public class Test {
    public static void main(String[] args) {
        ClassBuilder cb = ClassBuilder.of("module-info").majorVersion(53)
            .access(ClassBuilder.ACC_MODULE).superClass(null);
        ByteArrayOutputStream mod = new ByteArrayOutputStream();
        ClassBuilder.writeU2(mod, cb.cp().module("bad.pkgs"));
        ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 1); ClassBuilder.writeU2(mod, cb.cp().module("java.base")); ClassBuilder.writeU2(mod, 0x8000); ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0);
        cb.withAttribute("Module", mod.toByteArray());
        ByteArrayOutputStream mp = new ByteArrayOutputStream();
        ClassBuilder.writeU2(mp, 1);
        ClassBuilder.writeU2(mp, cb.cp().classInfo("p/NotAPackage")); // Class instead of Package!
        cb.withAttribute("ModulePackages", mp.toByteArray());
        try {
            ModuleDescriptor.read(ByteBuffer.wrap(cb.build()));
            throw new AssertionError("Class constant in ModulePackages accepted");
        } catch (InvalidModuleDescriptorException expected) {}
        System.out.println("JVMS.4.7.26.PACKAGES passed");
    }
}
