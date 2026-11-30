import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFDIV");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.fconst(20.0f).fconst(4.0f).u1(0x6E).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFDIV", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 5) throw new AssertionError("JVMS.6.FDIV expected 5, got " + res);
        System.out.println("JVMS.6.FDIV passed");
    }
}
