import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDCMPG");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.dconst(Double.NaN).dconst(1.0d).u1(0x98).ireturn());
        Class<?> cls = new MemoryLoader().define("OpDCMPG", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 1) throw new AssertionError("JVMS.6.DCMPG expected 1, got " + res);
        System.out.println("JVMS.6.DCMPG passed");
    }
}
