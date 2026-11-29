import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpCheckcast");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.ldcString("ok").checkcast("java/lang/String").invokevirtual("java/lang/String", "length", "()I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpCheckcast", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 2) throw new AssertionError("JVMS.7.CHECKCAST expected 2, got " + res);
        System.out.println("JVMS.7.CHECKCAST passed");
    }
}
