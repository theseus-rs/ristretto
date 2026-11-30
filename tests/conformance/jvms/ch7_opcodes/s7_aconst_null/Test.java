import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("OpAconstNull").withMethod(9, "run", "()Ljava/lang/Object;", 1, 0, c -> c.u1(0x01).areturn());
        if (new MemoryLoader().define("OpAconstNull", cb.build()).getMethod("run").invoke(null) != null) throw new AssertionError();
        System.out.println("JVMS.7.ACONST_NULL passed");
    }
}
