import support.*;
import java.io.ByteArrayOutputStream;
import java.lang.module.InvalidModuleDescriptorException;
import java.lang.module.ModuleDescriptor;
import java.nio.ByteBuffer;
public class Test {
    static ClassBuilder baseMod() {
        ClassBuilder cb = ClassBuilder.of("module-info").majorVersion(53)
            .access(ClassBuilder.ACC_MODULE).superClass(null);
        ByteArrayOutputStream mod = new ByteArrayOutputStream();
        ClassBuilder.writeU2(mod, cb.cp().module("pkgs.mod"));
        ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 1); ClassBuilder.writeU2(mod, cb.cp().module("java.base")); ClassBuilder.writeU2(mod, 0x8000); ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0);
        cb.withAttribute("Module", mod.toByteArray());
        return cb;
    }
    public static void main(String[] args) {
        ClassBuilder ok = baseMod();
        ByteArrayOutputStream mp = new ByteArrayOutputStream();
        ClassBuilder.writeU2(mp, 2);
        ClassBuilder.writeU2(mp, ok.cp().packageInfo("p/a"));
        ClassBuilder.writeU2(mp, ok.cp().packageInfo("p/b"));
        ok.withAttribute("ModulePackages", mp.toByteArray());
        ModuleDescriptor md = ModuleDescriptor.read(ByteBuffer.wrap(ok.build()));
        if (!md.packages().contains("p.a") || !md.packages().contains("p.b")) throw new AssertionError("ModulePackages");
        // Duplicate ModulePackages must be rejected
        ClassBuilder dup = baseMod();
        ByteArrayOutputStream mp1 = new ByteArrayOutputStream();
        ClassBuilder.writeU2(mp1, 1); ClassBuilder.writeU2(mp1, dup.cp().packageInfo("p/a"));
        dup.withAttribute("ModulePackages", mp1.toByteArray()).withAttribute("ModulePackages", mp1.toByteArray());
        try {
            ModuleDescriptor.read(ByteBuffer.wrap(dup.build()));
            throw new AssertionError("duplicate ModulePackages accepted");
        } catch (InvalidModuleDescriptorException expected) {}
        System.out.println("JVMS.4.7.26 passed");
    }
}
