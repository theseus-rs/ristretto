import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpInstanceof");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.ldcString("ok").instanceOf("java/lang/CharSequence").ireturn());
        Class<?> cls = new MemoryLoader().define("OpInstanceof", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 1) throw new AssertionError("JVMS.6.INSTANCEOF expected 1, got " + res);
        System.out.println("JVMS.6.INSTANCEOF passed");
    }
}
