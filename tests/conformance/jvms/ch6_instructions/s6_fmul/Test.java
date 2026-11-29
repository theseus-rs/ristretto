import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFMUL");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.fconst(3.0f).fconst(4.0f).u1(0x6A).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFMUL", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 12) throw new AssertionError("JVMS.6.FMUL expected 12, got " + res);
        System.out.println("JVMS.6.FMUL passed");
    }
}
