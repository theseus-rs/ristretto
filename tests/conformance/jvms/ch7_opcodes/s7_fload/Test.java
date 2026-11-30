import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFload");
        cb.withMethod(9, "run", "()I", 1, 6, c -> c.fconst(44.0f).u1(0x38).u1(5).u1(0x17).u1(5).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFload", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 44) throw new AssertionError("JVMS.7.FLOAD expected 44, got " + res);
        System.out.println("JVMS.7.FLOAD passed");
    }
}
