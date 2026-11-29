import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpSALOAD");
        cb.withMethod(9, "run", "()I", 5, 0, c -> c.iconst(1).newarray(9).dup().iconst(0).sipush(-300).sastore().iconst(0).u1(0x35).ireturn());
        Class<?> cls = new MemoryLoader().define("OpSALOAD", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -300) throw new AssertionError("JVMS.7.SALOAD expected -300, got " + res);
        System.out.println("JVMS.7.SALOAD passed");
    }
}
