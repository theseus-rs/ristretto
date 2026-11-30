import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFCMPG");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.fconst(Float.NaN).fconst(1.0f).u1(0x96).ireturn());
        Class<?> cls = new MemoryLoader().define("OpFCMPG", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 1) throw new AssertionError("JVMS.7.FCMPG expected 1, got " + res);
        System.out.println("JVMS.7.FCMPG passed");
    }
}
