import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6AconstNull").withMethod(9, "run", "()Ljava/lang/Object;", 1, 0, c -> c.aconstNull().areturn());
        if (new MemoryLoader().define("Ch6AconstNull", cb.build()).getMethod("run").invoke(null) != null) throw new AssertionError();
        System.out.println("JVMS.6.ACONST_NULL passed");
    }
}
