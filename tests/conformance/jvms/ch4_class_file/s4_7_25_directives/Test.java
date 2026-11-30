import support.*;
import java.io.ByteArrayOutputStream;
import java.lang.module.ModuleDescriptor;
import java.nio.ByteBuffer;
public class Test {
    public static void main(String[] args) {
        ClassBuilder cb = ClassBuilder.of("module-info").majorVersion(53)
            .access(ClassBuilder.ACC_MODULE).superClass(null);
        ByteArrayOutputStream mod = new ByteArrayOutputStream();
        ClassBuilder.writeU2(mod, cb.cp().module("dir.mod"));
        ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0);
        // requires java.base
        ClassBuilder.writeU2(mod, 1);
        ClassBuilder.writeU2(mod, cb.cp().module("java.base")); ClassBuilder.writeU2(mod, 0x8000); ClassBuilder.writeU2(mod, 0);
        // exports com/ex to target.mod
        ClassBuilder.writeU2(mod, 1);
        ClassBuilder.writeU2(mod, cb.cp().packageInfo("com/ex")); ClassBuilder.writeU2(mod, 0);
        ClassBuilder.writeU2(mod, 1); ClassBuilder.writeU2(mod, cb.cp().module("target.mod"));
        // opens com/op
        ClassBuilder.writeU2(mod, 1);
        ClassBuilder.writeU2(mod, cb.cp().packageInfo("com/op")); ClassBuilder.writeU2(mod, 0); ClassBuilder.writeU2(mod, 0);
        // uses com/ex/Svc
        ClassBuilder.writeU2(mod, 1);
        ClassBuilder.writeU2(mod, cb.cp().classInfo("com/ex/Svc"));
        // provides com/ex/Svc with com/op/SvcImpl
        ClassBuilder.writeU2(mod, 1);
        ClassBuilder.writeU2(mod, cb.cp().classInfo("com/ex/Svc"));
        ClassBuilder.writeU2(mod, 1); ClassBuilder.writeU2(mod, cb.cp().classInfo("com/op/SvcImpl"));
        cb.withAttribute("Module", mod.toByteArray());
        ModuleDescriptor md = ModuleDescriptor.read(ByteBuffer.wrap(cb.build()));
        if (md.exports().size() != 1 || md.opens().size() != 1 || !md.uses().contains("com.ex.Svc") || md.provides().size() != 1) {
            throw new AssertionError("directives mismatch");
        }
        System.out.println("JVMS.4.7.25.DIRECTIVES passed");
    }
}
