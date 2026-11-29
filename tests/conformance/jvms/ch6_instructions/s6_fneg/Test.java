import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFNEG");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.fconst(7.0f).u1(0x76).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFNEG", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -7) throw new AssertionError("JVMS.6.FNEG expected -7, got " + res);
        System.out.println("JVMS.6.FNEG passed");
    }
}
