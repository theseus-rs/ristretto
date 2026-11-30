import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIfAcmpne");
        cb.withMethod(9, "run", "()I", 2, 0, c -> {
            CodeBuilder.Label hit = c.newLabel();
            c.sameFrames(hit);
            c.aconstNull().ldcString("x").ifAcmpne(hit).iconst(0).ireturn().label(hit).iconst(1).ireturn();
        });
        Class<?> cls = new MemoryLoader().define("OpIfAcmpne", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 1) throw new AssertionError("JVMS.6.IF_ACMPNE expected 1, got " + res);
        System.out.println("JVMS.6.IF_ACMPNE passed");
    }
}
