import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpInvokeinterface");
        cb.withMethod(9, "run", "()I", 2, 0, c -> c.ldcString("hello").invokeinterface("java/lang/CharSequence", "length", "()I", 1).ireturn());
        Class<?> cls = new MemoryLoader().define("OpInvokeinterface", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 5) throw new AssertionError("JVMS.6.INVOKEINTERFACE expected 5, got " + res);
        System.out.println("JVMS.6.INVOKEINTERFACE passed");
    }
}
