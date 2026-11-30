import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpInvokevirtual");
        cb.withMethod(9, "run", "()I", 2, 0, c -> c.ldcString("abcd").invokevirtual("java/lang/String", "length", "()I").ireturn());
        Class<?> cls = new MemoryLoader().define("OpInvokevirtual", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 4) throw new AssertionError("JVMS.7.INVOKEVIRTUAL expected 4, got " + res);
        System.out.println("JVMS.7.INVOKEVIRTUAL passed");
    }
}
