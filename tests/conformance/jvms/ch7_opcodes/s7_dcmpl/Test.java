import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDCMPL");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.dconst(Double.NaN).dconst(1.0d).u1(0x97).ireturn());
        Class<?> cls = new MemoryLoader().define("OpDCMPL", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -1) throw new AssertionError("JVMS.7.DCMPL expected -1, got " + res);
        System.out.println("JVMS.7.DCMPL passed");
    }
}
