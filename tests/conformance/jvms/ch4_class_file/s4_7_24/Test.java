import support.*;
import java.io.ByteArrayOutputStream;
import java.lang.reflect.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("MethodParamsClass");
        ClassBuilder.Member m = cb.addMethod(9, "f", "(II)I");
        CodeBuilder code = new CodeBuilder(cb.cp(), 2, 2);
        code.iload(0).iload(1).iadd().ireturn();
        // Attach Code + MethodParameters (param 0 named "alpha" final, param 1 unnamed name_index=0)
        cb.withMethod(9, "g", "(II)I", 2, 2, c -> c.iload(0).iload(1).iadd().ireturn());
        // Actually attach MethodParameters to the second method:
        ClassBuilder cb2 = ClassBuilder.of("MethodParamsClean");
        cb2.withMethod(9, "g", "(II)I", 2, 2, c -> c.iload(0).iload(1).iadd().ireturn());
        // Rebuild via Member so we can attach MethodParameters cleanly
        ClassBuilder cb3 = ClassBuilder.of("MethodParamsReal");
        ClassBuilder.Member m3 = cb3.addMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "g", "(II)I");
        m3.attributes.add(new ClassBuilder.Attribute(cb3.cp().utf8("Code"),
            new byte[]{0,2, 0,2, 0,0,0,4, 0x1A,0x1B,0x60,(byte)0xAC, 0,0, 0,0}));
        ByteArrayOutputStream mp = new ByteArrayOutputStream();
        mp.write(2); // parameters_count
        ClassBuilder.writeU2(mp, cb3.cp().utf8("alpha"));
        ClassBuilder.writeU2(mp, ClassBuilder.ACC_FINAL);
        ClassBuilder.writeU2(mp, 0); // unnamed
        ClassBuilder.writeU2(mp, ClassBuilder.ACC_SYNTHETIC);
        m3.attributes.add(new ClassBuilder.Attribute(cb3.cp().utf8("MethodParameters"), mp.toByteArray()));
        Class<?> cls = new MemoryLoader().define("MethodParamsReal", cb3.build());
        Parameter[] ps = cls.getMethod("g", int.class, int.class).getParameters();
        if (ps.length != 2 || !ps[0].isNamePresent() || !"alpha".equals(ps[0].getName()) || !Modifier.isFinal(ps[0].getModifiers())) {
            throw new AssertionError("param 0 mismatch");
        }
        if (ps[1].isNamePresent() || !ps[1].isSynthetic()) throw new AssertionError("param 1 unnamed/synthetic mismatch");
        System.out.println("JVMS.4.7.24 passed");
    }
}
