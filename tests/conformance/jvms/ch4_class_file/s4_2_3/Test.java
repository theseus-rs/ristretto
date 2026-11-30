import support.*;
import java.io.ByteArrayOutputStream;
import java.lang.module.ModuleDescriptor;
import java.nio.ByteBuffer;
public class Test {
    public static void main(String[] args) {
        // JVMS 4.2.3: module name escaping (\@ -> @) and internal package name (p/q -> p.q).
        ClassBuilder cb = ClassBuilder.of("module-info").majorVersion(53)
            .access(ClassBuilder.ACC_MODULE).superClass(null);
        ByteArrayOutputStream mod = new ByteArrayOutputStream();
        ClassBuilder.writeU2(mod, cb.cp().module("mod\\@v1"));
        ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 1);
        ClassBuilder.writeU2(mod, cb.cp().module("java.base"));
        ClassBuilder.writeU2(mod, 0x8000);
        ClassBuilder.writeU2(mod, 0);
        // 1 export: p/q
        ClassBuilder.writeU2(mod, 1);
        ClassBuilder.writeU2(mod, cb.cp().packageInfo("p/q"));
        ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 0); // opens
        ClassBuilder.writeU2(mod, 0); // uses
        ClassBuilder.writeU2(mod, 0); // provides
        cb.withAttribute("Module", mod.toByteArray());
        ModuleDescriptor md = ModuleDescriptor.read(ByteBuffer.wrap(cb.build()));
        if (!"mod@v1".equals(md.name())) throw new AssertionError("unescaped module name: " + md.name());
        if (!md.exports().iterator().next().source().equals("p.q")) throw new AssertionError("package name");
        System.out.println("JVMS.4.2.3 passed");
    }
}
