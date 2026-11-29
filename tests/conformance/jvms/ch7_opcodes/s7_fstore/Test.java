import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFstore");
        cb.withMethod(9, "run", "()I", 1, 6, c -> c.fconst(53.0f).u1(0x38).u1(4).fload(4).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFstore", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 53) throw new AssertionError("JVMS.7.FSTORE expected 53, got " + res);
        System.out.println("JVMS.7.FSTORE passed");
    }
}
