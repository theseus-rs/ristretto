import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDREM");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.dconst(11.0d).dconst(3.0d).u1(0x73).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDREM", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 2) throw new AssertionError("JVMS.7.DREM expected 2, got " + res);
        System.out.println("JVMS.7.DREM passed");
    }
}
