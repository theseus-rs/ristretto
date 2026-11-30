import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDALOAD");
        cb.withMethod(9, "run", "()I", 5, 0, c -> c.iconst(1).newarray(7).dup().iconst(0).dconst(83.0d).dastore().iconst(0).u1(0x31).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDALOAD", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 83) throw new AssertionError("JVMS.7.DALOAD expected 83, got " + res);
        System.out.println("JVMS.7.DALOAD passed");
    }
}
