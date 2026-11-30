import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpAreturn")
            .withMethod(9, "run", "()Ljava/lang/String;", 1, 0, c -> c.ldcString("ok").u1(0xB0));
        Class<?> cls = new MemoryLoader().define("OpAreturn", cb.build());
        if (!"ok".equals(cls.getMethod("run").invoke(null))) throw new AssertionError("JVMS.7.ARETURN");
        System.out.println("JVMS.7.ARETURN passed");
    }
}
