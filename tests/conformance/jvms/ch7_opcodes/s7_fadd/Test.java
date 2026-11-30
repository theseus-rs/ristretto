import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFADD");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.fconst(10.0f).fconst(2.0f).u1(0x62).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFADD", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 12) throw new AssertionError("JVMS.7.FADD expected 12, got " + res);
        System.out.println("JVMS.7.FADD passed");
    }
}
