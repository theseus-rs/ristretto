import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDSUB");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.dconst(20.0d).dconst(4.0d).u1(0x67).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDSUB", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 16) throw new AssertionError("JVMS.6.DSUB expected 16, got " + res);
        System.out.println("JVMS.6.DSUB passed");
    }
}
