import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFCMPL");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.fconst(Float.NaN).fconst(1.0f).u1(0x95).ireturn());
        Class<?> cls = new MemoryLoader().define("OpFCMPL", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -1) throw new AssertionError("JVMS.6.FCMPL expected -1, got " + res);
        System.out.println("JVMS.6.FCMPL passed");
    }
}
