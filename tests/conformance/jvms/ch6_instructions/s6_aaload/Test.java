import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpAALOAD");
        cb.withMethod(9, "run", "()I", 5, 0, c -> c.iconst(1).anewarray("java/lang/String").dup().iconst(0).ldcString("ok").aastore().iconst(0).u1(0x32).invokevirtual("java/lang/String", "length", "()I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpAALOAD", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 2) throw new AssertionError("JVMS.6.AALOAD expected 2, got " + res);
        System.out.println("JVMS.6.AALOAD passed");
    }
}
