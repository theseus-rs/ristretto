import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIALOAD");
        cb.withMethod(9, "run", "()I", 5, 0, c -> c.iconst(1).newarray(10).dup().iconst(0).bipush(77).iastore().iconst(0).u1(0x2E).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIALOAD", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 77) throw new AssertionError("JVMS.6.IALOAD expected 77, got " + res);
        System.out.println("JVMS.6.IALOAD passed");
    }
}
