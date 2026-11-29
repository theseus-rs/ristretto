import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpF2D");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.fconst(11.0f).u1(0x8D).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpF2D", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 11) throw new AssertionError("JVMS.7.F2D expected 11, got " + res);
        System.out.println("JVMS.7.F2D passed");
    }
}
